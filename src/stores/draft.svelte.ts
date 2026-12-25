import {
  createIpcChannel,
  getIpcTransportAdapter,
  isTauriRuntime,
  listenIpcEvent,
  type AiCommitMode,
  type AiGenerateCommitRequest,
  type CommitRequest,
  type HeadKind,
  type IpcChannelLike,
  type IpcStreamFrame,
  type RepoOperationKind,
  type RepoSnapshot,
  type UnlistenFn,
} from '$lib/ipc';
import {
  type RefTreeSnapshot,
} from '$lib/ipc_m11';
import {
  getActionById,
  type ActionRuntimeContext,
  type FocusScope,
} from '$lib/actions';
import {
  actionsStore,
  shouldInterceptShortcut,
  type ActionsStore,
} from '$stores/actions.svelte';

// 纯模块（校验/类型、文本解析、IPC 适配、脱敏与辅助）从 ./draft/* 具名引入并保持原入口导出
import {
  SUBJECT_SOFT_LIMIT,
  BODY_LINE_SOFT_LIMIT,
  REPO_COMMIT_HOOK_OUTPUT_EVENT,
  MAX_AI_REQUEST_TERMINALS,
  MAX_SEEN_REQUEST_IDS,
  DEFAULT_TERMINAL_FRAME_GRACE_MS,
  DEFAULT_DRAFT_WINDOW_ID,
  AI_GENERATE_ACTION_ID,
} from './draft/types';
import type {
  AppError,
  CommitHookOutputEvent,
  AiConfirmedConfigBinding,
  AiStreamPhase,
  AiStreamTerminalKind,
  AiStreamApplyMode,
  AiControlsUiState,
  AiShortcutPlatform,
  DraftUpdatePatch,
  DraftCommitParams,
  PendingLatestVersions,
  CommitExecutor,
  SnapshotRefresher,
  SnapshotApplier,
  CommitOperationCanceller,
  DraftCommitOptions,
  DraftCommitResult,
  AmendBaselineLoader,
  PreAmendDraftBackup,
  AmendBaselineState,
  SetAmendOptions,
  AmendToggleResult,
  CreateDraftStoreOptions,
  AmendDraftModifiedFields,
  AmendSnapshotCheckTarget,
  ConfirmAmendTargetOptions,
  SyncRepoRefsOptions,
} from './draft/types';
export {
  SUBJECT_SOFT_LIMIT,
  BODY_LINE_SOFT_LIMIT,
  NO_VERIFY_SCOPE_NOTE,
  REPO_COMMIT_HOOK_OUTPUT_EVENT,
  MAX_AI_REQUEST_TERMINALS,
  MAX_SEEN_REQUEST_IDS,
  DEFAULT_TERMINAL_FRAME_GRACE_MS,
  DEFAULT_DRAFT_WINDOW_ID,
  AI_GENERATE_ACTION_ID,
} from './draft/types';
export type {
  AppError,
  CommitHookOutputEvent,
  AiConfirmedConfigBinding,
  AiStreamPhase,
  AiStreamTerminalKind,
  AiStreamApplyMode,
  AiControlsUiState,
  AiShortcutPlatform,
  DraftUpdatePatch,
  DraftCommitParams,
  PendingLatestVersions,
  CommitExecutor,
  SnapshotRefresher,
  SnapshotApplier,
  DraftCommitStartContext,
  DraftCommitSettledContext,
  CommitOperationCanceller,
  DraftCommitOptions,
  DraftCommitResult,
  ParsedFenceLine,
  ParsedCommitPreview,
  AmendBaselineLoader,
  PreAmendDraftBackup,
  AmendBaselineState,
  SetAmendOptions,
  AmendToggleResult,
  CreateDraftStoreOptions,
  AmendDraftModifiedFields,
  AmendSnapshotCheckTarget,
  ConfirmAmendTargetOptions,
  SyncRepoRefsOptions,
  AmendPushedRiskEvaluation,
} from './draft/types';
import type {
  DomFocusElementLike,
  AiKeyboardEventLike,
  AiDraftSnapshot,
  AiManuallyEditedFields,
  AiStreamCancelReason,
  AiStreamIdentity,
  AiActiveStreamMetadata,
  AiStreamTerminalRecord,
  AiRequestDispatchState,
  AiCancelLifecyclePhase,
  AiCancelLifecycleEvent,
  AiStopGenerationResult,
  AiCancelStatusRecord,
  AiCancelRetryResult,
  AiCancelErrorCallback,
  AiStreamFrameContext,
  AiStreamCancelCallback,
  AiGenerationTransport,
  StartAiGenerationParams,
  StartAiGenerationOptions,
  StopAiGenerationOptions,
  AiGenerationSkipReason,
  AiGenerationOutcome,
  AiGenerationHandle,
} from './draft/ai-types';
export type {
  DomFocusElementLike,
  AiKeyboardEventLike,
  AiDraftSnapshot,
  AiManuallyEditedFields,
  AiConfigurationReadiness,
  ResolvedDomFocusContext,
  AiStreamCancelReason,
  AiStreamIdentity,
  AiActiveStreamMetadata,
  AiStreamTerminalRecord,
  AiCancelAttemptStatus,
  AiRequestDispatchState,
  AiCancelLifecyclePhase,
  AiCancelLifecycleEvent,
  AiStopGenerationResult,
  AiCancelStatusRecord,
  AiCancelRetryResult,
  AiCancelErrorContext,
  AiCancelErrorCallback,
  AiStreamFrameContext,
  AiStreamCancelCallback,
  AiGenerationTransport,
  StartAiGenerationParams,
  StartAiGenerationOptions,
  StopAiGenerationOptions,
  AiGenerationSkipReason,
  AiGenerationOutcome,
  AiGenerationHandle,
} from './draft/ai-types';
import {
  isFiniteNumber,
  normalizeOid,
  generateUniqueEntropy,
  allocateStoreInstanceSeq,
  allocateAiRequestSeq,
  allocateCommitOpSeq,
  addBoundedSetEntry,
  setBoundedMapEntry,
} from './draft/primitives';
import {
  countCodePoints,
  computeBodyMaxLineLength,
  parseCommitMessagePreview,
  extractErrorStderr,
  extractHookLogLines,
} from './draft/commit-message';
export {
  countCodePoints,
  computeBodyMaxLineLength,
  parseFenceLine,
  stripOuterMarkdownFence,
  parseCommitMessagePreview,
  parseCommitMessage,
  extractErrorStderr,
  extractHookLogLines,
  getCommitErrorGuidance,
} from './draft/commit-message';
import {
  isIpcStreamFrame,
  isCommitHookOutputEvent,
  invokeRepoCommit,
  invokeRepoGetSnapshot,
  invokeRepoGetAmendBaseline,
  isPromiseLikeChannel,
  invokeCancelOperation,
  defaultAiGenerationTransport,
} from './draft/ipc-adapter';
export {
  isIpcStreamFrame,
  invokeRepoCommit,
  invokeRepoGetSnapshot,
  invokeRepoGetAmendBaseline,
  invokeAiGenerateCommitMessage,
  invokeAiCancelGeneration,
  invokeCancelOperation,
  syncDispatchedAiConfigVersionFloor,
  invokeSyncAiRuntimeConfig,
  invokeClearAiRuntimeConfig,
  invokeCancelRepoAiGenerations,
  defaultAiGenerationTransport,
} from './draft/ipc-adapter';
export type { AiRuntimeConfigSyncPayload } from './draft/ipc-adapter';
import {
  applyPushedRiskToAmendBaseline,
  computeRepoRefsFingerprint,
  evaluateAmendPushedRiskFromRefs,
  deriveAmendBaselineState,
  getAmendUnavailableReason,
} from './draft/amend-baseline';
export {
  formatUpstreamRefLabel,
  buildAmendPushedWarningMessage,
  evaluateAmendPushedRiskFromRefs,
  deriveAmendBaselineState,
  getAmendUnavailableReason,
} from './draft/amend-baseline';
import { sanitizeAiErrorMessage, sanitizeAiError, normalizeAndSanitizeError } from './draft/ai-redaction';
export { sanitizeAiErrorMessage, sanitizeAiError } from './draft/ai-redaction';
import { getAiErrorGuidance } from './draft/ai-readiness';
export { getAiErrorGuidance, evaluateAiConfigurationReadiness } from './draft/ai-readiness';
import { resolveDomFocusContext } from './draft/dom-focus';
export { resolveDomFocusContext } from './draft/dom-focus';
import { detectAiShortcutPlatform, getAiGenerateShortcutLabel, matchesAiGenerateShortcut } from './draft/ai-shortcuts';
export {
  detectAiShortcutPlatform,
  getAiGenerateShortcutLabel,
  formatAiKeyboardEventShortcut,
  matchesAiGenerateShortcut,
} from './draft/ai-shortcuts';
import { normalizeConfirmedAiConfigBinding, resolveTerminalFrameGraceMs } from './draft/store-config';


/** 单个仓库的隔离草稿与提交状态槽 */
interface RepoDraftSlot {
  subject: string;
  body: string;
  draftRevision: number;
  noVerify: boolean;
  amend: boolean;
  preAmendDraft: PreAmendDraftBackup | null;
  amendBaseline: AmendBaselineState | null;
  amendBaselineError: AppError | null;
  amendBaselineApplied: boolean;
  amendDraftModifiedFields: AmendDraftModifiedFields;
  amendTargetConfirmationRequired: boolean;
  amendDriftedFromHeadOid: string | null;
  amendBaselineAttempted: boolean;
  latestRepoRefs: RefTreeSnapshot | null;
  lastSyncedRefsFingerprint: string | null;
  hookLogs: string[];
  lastError: AppError | null;
  lastErrorStderr: string | null;
  knownIndexVersion: number | null;
  knownHeadOid: string | null;
  hasKnownHeadOid: boolean;
  knownHeadKind: HeadKind | null;
  knownOperationKind: RepoOperationKind;
  knownConflictCount: number;
  requiresRefreshReview: boolean;
  pendingLatestVersions: PendingLatestVersions | null;
  refreshedSnapshot: RepoSnapshot | null;
  snapshotAppliedForReview: boolean;
  minRequiredStateVersion: number | null;
  minRequiredIndexVersion: number | null;
}

function createEmptyRepoSlot(overrides?: Partial<RepoDraftSlot>): RepoDraftSlot {
  return {
    subject: '',
    body: '',
    draftRevision: 1,
    noVerify: false,
    amend: false,
    preAmendDraft: null,
    amendBaseline: null,
    amendBaselineError: null,
    amendBaselineApplied: false,
    amendDraftModifiedFields: { subject: false, body: false },
    amendTargetConfirmationRequired: false,
    amendDriftedFromHeadOid: null,
    amendBaselineAttempted: false,
    latestRepoRefs: null,
    lastSyncedRefsFingerprint: null,
    hookLogs: [],
    lastError: null,
    lastErrorStderr: null,
    knownIndexVersion: null,
    knownHeadOid: null,
    hasKnownHeadOid: false,
    knownHeadKind: null,
    knownOperationKind: 'None',
    knownConflictCount: 0,
    requiresRefreshReview: false,
    pendingLatestVersions: null,
    refreshedSnapshot: null,
    snapshotAppliedForReview: false,
    minRequiredStateVersion: null,
    minRequiredIndexVersion: null,
    ...overrides,
  };
}











/** 创建按仓库隔离草稿与提交选项、并严格隔离 AI 流式预览的 Store 实例 */
export function createDraftStore(
  initial?: string | null | CreateDraftStoreOptions,
) {
  const optionsObj =
    typeof initial === 'object' && initial !== null ? initial : undefined;
  const initialRepoId =
    typeof initial === 'string' || initial === null
      ? initial
      : (optionsObj?.repoId ?? null);
  const initialIndexVersion = optionsObj?.indexVersion ?? null;
  const hasInitialHeadOid = optionsObj?.headOid !== undefined;
  const initialHeadOid = hasInitialHeadOid ? normalizeOid(optionsObj.headOid) : null;
  const initialHeadKind = optionsObj?.headKind ?? null;
  const initialWindowId =
    typeof optionsObj?.windowId === 'string' && optionsObj.windowId.trim().length > 0
      ? optionsObj.windowId.trim()
      : DEFAULT_DRAFT_WINDOW_ID;
  const initialSubject = optionsObj?.initialSubject ?? '';
  const initialBody = optionsObj?.initialBody ?? '';
  const initialDraftRevision =
    optionsObj?.initialDraftRevision !== undefined &&
    isFiniteNumber(optionsObj.initialDraftRevision) &&
    optionsObj.initialDraftRevision >= 1
      ? optionsObj.initialDraftRevision
      : 1;
  const defaultRefreshSnapshot = optionsObj?.refreshSnapshot ?? null;
  const defaultOnSnapshotRefreshed = optionsObj?.onSnapshotRefreshed ?? null;
  const defaultAmendBaselineLoader = optionsObj?.amendBaselineLoader ?? null;
  const defaultAiTransport = optionsObj?.aiTransport ?? defaultAiGenerationTransport;
  const defaultOnCancelError = optionsObj?.onCancelError ?? null;
  const maxRequestHistory =
    optionsObj?.maxRequestHistory !== undefined &&
    isFiniteNumber(optionsObj.maxRequestHistory) &&
    optionsObj.maxRequestHistory >= 1
      ? Math.floor(optionsObj.maxRequestHistory)
      : MAX_AI_REQUEST_TERMINALS;
  const maxSeenRequestIds = Math.max(MAX_SEEN_REQUEST_IDS, maxRequestHistory * 2);
  const defaultTerminalFrameGraceMs = resolveTerminalFrameGraceMs(
    optionsObj?.terminalFrameGraceMs,
    DEFAULT_TERMINAL_FRAME_GRACE_MS,
  );
  const storeInstanceId = `s${allocateStoreInstanceSeq()}-${generateUniqueEntropy().slice(0, 6)}`;

  // 按 repoId 独立维护各仓库草稿槽与提交诊断状态，切仓 A->B->A 绝不串仓也绝不丢稿
  const repoSlots = new Map<string, RepoDraftSlot>();

  // ── 当前激活仓库的用户草稿与提交状态（与 AI 流式预览严格隔离） ──
  let repoId = $state<string | null>(initialRepoId);
  let windowId = $state<string>(initialWindowId);
  let subject = $state<string>(initialSubject);
  let body = $state<string>(initialBody);
  let draftRevision = $state<number>(initialDraftRevision);
  let noVerify = $state<boolean>(false);
  let amend = $state<boolean>(false);
  let preAmendDraft = $state<PreAmendDraftBackup | null>(null);
  let amendBaseline = $state<AmendBaselineState | null>(null);
  let amendBaselineLoading = $state<boolean>(false);
  let amendBaselineError = $state<AppError | null>(null);
  let amendBaselineApplied = $state<boolean>(false);
  let amendDraftModifiedFields = $state<AmendDraftModifiedFields>({
    subject: false,
    body: false,
  });
  let amendTargetConfirmationRequired = $state<boolean>(false);
  let amendDriftedFromHeadOid = $state<string | null>(null);
  let amendBaselineAttempted = $state<boolean>(false);
  let latestRepoRefs = $state<RefTreeSnapshot | null>(null);
  let lastSyncedRefsFingerprint = $state<string | null>(null);
  let submitting = $state<boolean>(false);
  let refreshInFlight = $state<boolean>(false);
  let hookLogs = $state<string[]>([]);
  let lastError = $state<AppError | null>(null);
  let lastErrorStderr = $state<string | null>(null);
  let requiresRefreshReview = $state<boolean>(false);
  let pendingLatestVersions = $state<PendingLatestVersions | null>(null);
  let refreshedSnapshot = $state<RepoSnapshot | null>(null);
  let snapshotAppliedForReview = $state<boolean>(false);
  let minRequiredStateVersion = $state<number | null>(null);
  let minRequiredIndexVersion = $state<number | null>(null);

  // ── AI 流式预览状态（不经用户显式采纳绝不回写草稿；失效后禁止采纳） ──
  let streamPhase = $state<AiStreamPhase>('idle');
  let activeStream = $state<AiStreamIdentity | null>(null);
  let activeRequest = $state<AiGenerateCommitRequest | null>(null);
  let streamBuffer = $state<string>('');
  let previewSubject = $state<string>('');
  let previewBody = $state<string>('');
  let lastSeq = $state<number>(0);
  let terminalSeen = $state<boolean>(false);
  let streamError = $state<AppError | null>(null);
  let streamProgressMessage = $state<string | null>(null);
  let cancelledByManualEdit = $state<boolean>(false);
  let previewInvalidated = $state<boolean>(false);
  let previewInvalidReason = $state<AiStreamCancelReason | null>(null);
  let activeStreamAmend = $state<boolean>(false);
  let activeStreamCommitMode = $state<AiCommitMode>('normal');
  let activeStreamBaseOid = $state<string | null>(null);
  let activeStreamHasBaseOid = $state<boolean>(false);
  let activeStreamHeadOid = $state<string | null>(null);
  let activeStreamHasHeadOid = $state<boolean>(false);
  let activeStreamWindowId = $state<string>(initialWindowId);
  let preGenerationDraft = $state<AiDraftSnapshot | null>(null);
  let manuallyEditedFields = $state<AiManuallyEditedFields>({
    subject: false,
    body: false,
  });
  let directAppliedFields = $state<AiManuallyEditedFields>({
    subject: false,
    body: false,
  });
  let lastTerminalRecord = $state<AiStreamTerminalRecord | null>(null);
  let lastCancelError = $state<AppError | null>(null);
  let lastCancelErrorRequestId = $state<string | null>(null);
  let lastCancelRecord = $state<AiCancelStatusRecord | null>(null);
  let lastCancelLifecycle = $state<AiCancelLifecycleEvent | null>(null);
  let cancelLifecycleVersion = $state<number>(0);
  let streamSessionGeneration = $state<number>(0);
  let discardPreview = $state<boolean>(false);
  let activeDispatchState = $state<AiRequestDispatchState | null>(null);
  let confirmedAiConfigBinding = $state<AiConfirmedConfigBinding | null>(
    normalizeConfirmedAiConfigBinding(optionsObj?.confirmedAiConfigBinding ?? null),
  );

  interface TrackedAiRequestSession {
    readonly identity: AiStreamIdentity;
    readonly windowId: string;
    readonly transport: AiGenerationTransport;
    readonly onCancelError: AiCancelErrorCallback | null;
    dispatchState: AiRequestDispatchState;
    discardPreview: boolean;
    cancelReason: AiStreamCancelReason | null;
    channel: IpcChannelLike<IpcStreamFrame> | null;
    terminalGraceTimer: ReturnType<typeof setTimeout> | null;
    lastSeq: number;
    finalizeDone: (
      terminal: AiStreamTerminalKind,
      reason: AiStreamCancelReason | null,
      error: AppError | null,
    ) => void;
  }

  /** 清理单个追踪会话的终态帧宽限等待定时器（防定时器泄漏与过期触发，R2-NEW-P1-02） */
  function clearSessionTerminalGraceTimer(
    session: TrackedAiRequestSession | null,
  ): void {
    if (session !== null && session.terminalGraceTimer !== null) {
      clearTimeout(session.terminalGraceTimer);
      session.terminalGraceTimer = null;
    }
  }

  /** 判定指定请求是否处于后端取消在途或 cancel_failed 态（严禁宽限定时器覆写待重试取消失败态，R2-NEW-P1-02） */
  function isPendingOrFailedBackendCancel(requestId: string): boolean {
    if (inFlightBackendCancelPromises.has(requestId)) {
      return true;
    }
    const cancelStatus = cancelStatuses.get(requestId);
    if (cancelStatus !== undefined && cancelStatus.status === 'failed') {
      return true;
    }
    return cancelLifecycles.get(requestId)?.phase === 'cancel_failed';
  }

  /** 同步或清除当前已获后端确认的 AI 配置绑定（供 App.svelte 在同步确认/清空/恢复阻断时更新，P0-07 / R2-NEW-P0-01） */
  function setConfirmedAiConfigBinding(
    binding: AiConfirmedConfigBinding | null,
  ): void {
    confirmedAiConfigBinding = normalizeConfirmedAiConfigBinding(binding);
  }

  // 内部代际、已消费请求集合、有界终态记录、按请求隔离的在途会话与可重试取消状态（10I P0-09）
  let knownIndexVersion = $state<number | null>(initialIndexVersion);
  let knownHeadOid = $state<string | null>(initialHeadOid);
  let hasKnownHeadOid = $state<boolean>(hasInitialHeadOid);
  let knownHeadKind = $state<HeadKind | null>(initialHeadKind);
  let knownOperationKind = $state<RepoOperationKind>('None');
  let knownConflictCount = $state<number>(0);
  let amendBaselineRequestSeq = 0;
  let amendRiskReverifySeq = 0;
  const lastAmendBaselineLoaders = new Map<string, AmendBaselineLoader>();
  let activeCommitOperationId = $state<string | null>(null);
  let onCancelStream: AiStreamCancelCallback | null = null;
  let onCancelErrorStream: AiCancelErrorCallback | null = null;
  let activeApplyMode: AiStreamApplyMode = 'preview';
  let activeChannel: IpcChannelLike<IpcStreamFrame> | null = null;
  let activeTransport: AiGenerationTransport | null = null;
  let activeTransportRequestId: string | null = null;
  let activeTransportInFlight = false;
  let activeSession: TrackedAiRequestSession | null = null;
  let disposed = false;
  let activeFinalizeCallback:
    | ((
        terminal: AiStreamTerminalKind,
        reason: AiStreamCancelReason | null,
        error: AppError | null,
      ) => void)
    | null = null;
  let repoSwitchGeneration = $state<number>(1);
  let activeStreamSessionGen = 0;
  let lastHookEventSeq = 0;
  const seenRequestIds = new Set<string>();
  const requestTerminals = new Map<string, AiStreamTerminalRecord>();
  const requestDispatchStates = new Map<string, AiRequestDispatchState>();
  const trackedSessions = new Map<string, TrackedAiRequestSession>();
  const aiLifecycleListeners = new Set<() => void>();
  const inFlightBackendCancelPromises = new Map<string, Promise<AiCancelRetryResult>>();
  const succeededCancelRequestIds = new Set<string>();
  const cancelStatuses = new Map<string, AiCancelStatusRecord>();
  const cancelLifecycles = new Map<string, AiCancelLifecycleEvent>();
  const failedCancelTransports = new Map<string, AiGenerationTransport>();

  if (initialRepoId !== null) {
    repoSlots.set(
      initialRepoId,
      createEmptyRepoSlot({
        subject: initialSubject,
        body: initialBody,
        draftRevision: initialDraftRevision,
        knownIndexVersion: initialIndexVersion,
        knownHeadOid: initialHeadOid,
        hasKnownHeadOid,
        knownHeadKind: initialHeadKind,
      }),
    );
  }

  // ── 50/72 软提示派生值（仅提示，绝不截断） ──
  const subjectLength = $derived<number>(countCodePoints(subject));
  const subjectOverLimit = $derived<boolean>(subjectLength > SUBJECT_SOFT_LIMIT);
  const bodyMaxLineLength = $derived<number>(computeBodyMaxLineLength(body));
  const bodyOverLimit = $derived<boolean>(bodyMaxLineLength > BODY_LINE_SOFT_LIMIT);

  // ── Amend 能力门控、严格基准就绪校验与当前 AI 基准派生值（R1-P1-01 / R1-P1-02） ──
  const amendDisabledReason = $derived<string | null>(
    getAmendUnavailableReason({
      hasRepo: repoId !== null,
      headKind: knownHeadKind,
      operationKind: knownOperationKind,
      conflictCount: knownConflictCount,
      baseline: amendBaseline,
    }),
  );
  const canAmendCurrentRepo = $derived<boolean>(amendDisabledReason === null);

  /**
   * 评估当前 Amend 基准是否已加载、与仓库/HEAD 完全匹配且已通过 HEAD 漂移目标确认（R1-P1-01）：
   * - 非 Amend 模式下返回 `{ ready: true, reason: null }`；
   * - Amend 模式下严禁接受空基准、错仓基准、旧 HEAD 基准或未经确认的漂移目标。
   */
  function evaluateAmendReadiness(
    snapshotOverride?: AmendSnapshotCheckTarget | null,
  ): { ready: boolean; reason: string | null } {
    if (!amend) {
      return { ready: true, reason: null };
    }
    if (amendBaselineLoading) {
      return {
        ready: false,
        reason: '正在加载 Amend 基准信息，请稍候',
      };
    }

    if (snapshotOverride !== undefined) {
      if (snapshotOverride === null) {
        return {
          ready: false,
          reason: '请先打开本地仓库后再执行 Amend',
        };
      }
      if (repoId === null || snapshotOverride.repoId !== repoId) {
        return {
          ready: false,
          reason: '正在同步当前仓库 Amend 基准绑定，请稍候',
        };
      }
      const snapUnavailable = getAmendUnavailableReason({
        hasRepo: true,
        headKind: snapshotOverride.headKind,
        operationKind: snapshotOverride.operationKind,
        conflictCount: snapshotOverride.conflictCount,
        baseline: amendBaseline,
      });
      if (snapUnavailable !== null) {
        return { ready: false, reason: snapUnavailable };
      }
    } else if (amendDisabledReason !== null) {
      return { ready: false, reason: amendDisabledReason };
    }

    const expectedHead =
      snapshotOverride !== undefined && snapshotOverride !== null
        ? normalizeOid(snapshotOverride.headOid)
        : hasKnownHeadOid
          ? knownHeadOid
          : undefined;

    if (amendTargetConfirmationRequired) {
      if (
        amendBaseline === null ||
        repoId === null ||
        amendBaseline.repoId !== repoId ||
        (expectedHead !== undefined &&
          (expectedHead === null || amendBaseline.headOid !== expectedHead))
      ) {
        return {
          ready: false,
          reason: '仓库 HEAD 已发生变化，请先重新加载新 HEAD 基准并确认 Amend 目标后再继续',
        };
      }
      return {
        ready: false,
        reason: '仓库 HEAD 已发生变化，请先确认是否以新 HEAD 作为 Amend 目标（或取消 Amend）后再继续',
      };
    }

    if (amendBaseline === null) {
      return {
        ready: false,
        reason: 'Amend 基准信息尚未加载完成，请先重新加载当前 HEAD 基准后再执行 Amend',
      };
    }
    if (repoId === null || amendBaseline.repoId !== repoId) {
      return {
        ready: false,
        reason: 'Amend 基准所属仓库与当前仓库不匹配，请重新加载基准后再执行 Amend',
      };
    }
    if (!amendBaseline.hasHead || !amendBaseline.canAmend) {
      return {
        ready: false,
        reason: '当前仓库状态不允许执行 Amend（存在进行中操作或未解决冲突）',
      };
    }
    if (
      expectedHead !== undefined &&
      (expectedHead === null || amendBaseline.headOid !== expectedHead)
    ) {
      return {
        ready: false,
        reason: 'Amend 基准与当前仓库 HEAD 不匹配，请先重新加载并确认新目标后再执行 Amend',
      };
    }
    return { ready: true, reason: null };
  }

  const amendReadiness = $derived(evaluateAmendReadiness());
  const isAmendBaselineReady = $derived<boolean>(amend && amendReadiness.ready);
  const amendNotReadyReason = $derived<string | null>(
    amend && !amendReadiness.ready ? amendReadiness.reason : null,
  );
  const canAmendMessageOnlyNow = $derived<boolean>(
    amend &&
      canAmendCurrentRepo &&
      isAmendBaselineReady &&
      amendBaseline !== null &&
      amendBaseline.allowMessageOnlyAmend,
  );

  /** 供 App.svelte / Composer.svelte 结合实时快照复核当前 Amend 基准是否已就绪 */
  function isAmendBaselineReadyFor(
    snapshotOverride?: AmendSnapshotCheckTarget | null,
  ): boolean {
    if (!amend) {
      return false;
    }
    return evaluateAmendReadiness(snapshotOverride).ready;
  }

  /**
   * 评估当前 Amend 模式下是否允许发起 AI 生成（R1-P1-01）：
   * - 生产与全部已知 HEAD / 存在基准加载器 / 发生过漂移的场景均严格要求 `isAmendBaselineReady`；
   * - 仅在无头且未注入加载器、未绑定 HEAD、无漂移与无错误的纯兼容单测模式下保留既有无加载器回退。
   */
  function evaluateAmendAiReadiness(
    snapshotOverride?: AmendSnapshotCheckTarget | null,
  ): { allowed: boolean; reason: string | null } {
    if (!amend) {
      return { allowed: true, reason: null };
    }
    const readiness = evaluateAmendReadiness(snapshotOverride);
    if (readiness.ready) {
      return { allowed: true, reason: null };
    }
    const isLegacyHeadlessNoLoader =
      !amendBaselineLoading &&
      amendBaseline === null &&
      amendBaselineError === null &&
      !amendBaselineAttempted &&
      !amendTargetConfirmationRequired &&
      !hasKnownHeadOid &&
      resolveAmendBaselineLoader() === null &&
      (snapshotOverride === undefined ||
        (snapshotOverride !== null &&
          snapshotOverride.headKind !== 'Unborn' &&
          snapshotOverride.conflictCount === 0 &&
          snapshotOverride.operationKind === 'None'));
    if (isLegacyHeadlessNoLoader) {
      return { allowed: true, reason: null };
    }
    return { allowed: false, reason: readiness.reason };
  }

  /** 解析当前提交模式下 AI 生成应使用的基准 OID（普通模式取 HEAD，Amend 模式优先取首父 HEAD^1，根提交为 null） */
  function resolveAiBaseOid(fallbackHeadOid?: string | null): string | null {
    const fallbackNormalized =
      fallbackHeadOid !== undefined
        ? normalizeOid(fallbackHeadOid)
        : hasKnownHeadOid
          ? knownHeadOid
          : null;
    if (amend && amendBaseline !== null && amendBaseline.hasHead) {
      if (!hasKnownHeadOid || knownHeadOid === null || amendBaseline.headOid === knownHeadOid) {
        return amendBaseline.aiDiffParentOid;
      }
    }
    return fallbackNormalized;
  }

  /** 判定指定 baseOid 是否与当前提交模式及实时 HEAD/Amend 基准匹配 */
  function isBaseOidMatchingCurrentContext(candidateBaseOid: string | null): boolean {
    if (amend && amendBaseline !== null && amendBaseline.hasHead) {
      if (candidateBaseOid === amendBaseline.aiDiffParentOid) {
        return !hasKnownHeadOid || knownHeadOid === null || amendBaseline.headOid === knownHeadOid;
      }
      // 与后端 lib.rs 保持一致：Amend 模式下亦兼容直接传入待修订 HEAD OID 的既有调用方
      if (hasKnownHeadOid && candidateBaseOid === knownHeadOid) {
        return true;
      }
      return false;
    }
    return !hasKnownHeadOid || candidateBaseOid === knownHeadOid;
  }

  const effectiveAiBaseOid = $derived<string | null>(resolveAiBaseOid());

  // ── 当前提交模式与 AI 控制状态机派生值 ──
  const commitMode = $derived<AiCommitMode>(amend ? 'amend' : 'normal');
  const isGenerating = $derived<boolean>(streamPhase === 'streaming' && !terminalSeen);
  const aiUiState = $derived.by<AiControlsUiState>(() => {
    switch (streamPhase) {
      case 'streaming':
        return 'generating';
      case 'completed':
        return 'completed';
      case 'cancelled':
        return 'cancelled';
      case 'failed':
        return 'error';
      case 'idle':
        return 'idle';
    }
  });

  // ── 当前活跃流式会话元数据（绑定 repoId 与 windowId，P1-16） ──
  const activeStreamMeta = $derived<AiActiveStreamMetadata | null>(
    activeStream === null
      ? null
      : {
          requestId: activeStream.requestId,
          operationId: activeStream.operationId,
          repoId: activeStream.repoId,
          windowId: activeStreamWindowId,
          indexVersion: activeStream.indexVersion,
          draftRevision: activeStream.draftRevision,
          commitMode: activeStreamCommitMode,
          baseOid: activeStreamBaseOid,
        },
  );

  // ── AI 预览是否处于可安全采纳的有效态（取消、失败、手改、indexVersion/HEAD/mode/window 漂移或换仓均禁止采纳） ──
  const hasPreviewText = $derived<boolean>(
    previewSubject.trim().length > 0 ||
      previewBody.trim().length > 0 ||
      streamBuffer.trim().length > 0,
  );
  const baseOidMatchesActiveStream = $derived.by<boolean>(() => {
    if (activeStreamHasHeadOid && hasKnownHeadOid && activeStreamHeadOid !== knownHeadOid) {
      return false;
    }
    if (!activeStreamHasBaseOid) {
      return true;
    }
    return isBaseOidMatchingCurrentContext(activeStreamBaseOid);
  });
  const canAdoptPreview = $derived<boolean>(
    !previewInvalidated &&
      activeStream !== null &&
      (streamPhase === 'completed' || streamPhase === 'streaming') &&
      hasPreviewText &&
      (repoId === null || activeStream.repoId === repoId) &&
      activeStreamWindowId === windowId &&
      (knownIndexVersion === null || activeStream.indexVersion === knownIndexVersion) &&
      baseOidMatchesActiveStream &&
      activeStream.draftRevision === draftRevision &&
      activeStreamAmend === amend,
  );

  /** 将当前激活仓库的草稿与提交选项状态写回对应槽位（direct 未完成流期间对未手改字段持久保留原稿，绝不丢稿） */
  function persistCurrentSlot(): void {
    if (repoId === null) {
      return;
    }
    const preDraft =
      activeApplyMode === 'direct' && streamPhase === 'streaming' && !terminalSeen
        ? preGenerationDraft
        : null;
    const persistedSubject =
      preDraft !== null && !manuallyEditedFields.subject ? preDraft.subject : subject;
    const persistedBody =
      preDraft !== null && !manuallyEditedFields.body ? preDraft.body : body;

    repoSlots.set(repoId, {
      subject: persistedSubject,
      body: persistedBody,
      draftRevision,
      noVerify,
      amend,
      preAmendDraft: preAmendDraft === null ? null : { ...preAmendDraft },
      amendBaseline,
      amendBaselineError,
      amendBaselineApplied,
      amendDraftModifiedFields: { ...amendDraftModifiedFields },
      amendTargetConfirmationRequired,
      amendDriftedFromHeadOid,
      amendBaselineAttempted,
      latestRepoRefs,
      lastSyncedRefsFingerprint,
      hookLogs: [...hookLogs],
      lastError,
      lastErrorStderr,
      knownIndexVersion,
      knownHeadOid,
      hasKnownHeadOid,
      knownHeadKind,
      knownOperationKind,
      knownConflictCount,
      requiresRefreshReview,
      pendingLatestVersions:
        pendingLatestVersions === null ? null : { ...pendingLatestVersions },
      refreshedSnapshot,
      snapshotAppliedForReview,
      minRequiredStateVersion,
      minRequiredIndexVersion,
    });
  }

  /** 将指定槽位状态加载到当前激活视图 */
  function loadSlotIntoState(slot: RepoDraftSlot): void {
    subject = slot.subject;
    body = slot.body;
    draftRevision = slot.draftRevision;
    noVerify = slot.noVerify;
    amend = slot.amend;
    preAmendDraft = slot.preAmendDraft === null ? null : { ...slot.preAmendDraft };
    amendBaseline = slot.amendBaseline;
    amendBaselineError = slot.amendBaselineError;
    amendBaselineApplied = slot.amendBaselineApplied;
    amendDraftModifiedFields = { ...slot.amendDraftModifiedFields };
    amendTargetConfirmationRequired = slot.amendTargetConfirmationRequired;
    amendDriftedFromHeadOid = slot.amendDriftedFromHeadOid;
    amendBaselineAttempted = slot.amendBaselineAttempted;
    latestRepoRefs = slot.latestRepoRefs;
    lastSyncedRefsFingerprint = slot.lastSyncedRefsFingerprint;
    hookLogs = [...slot.hookLogs];
    lastError = slot.lastError;
    lastErrorStderr = slot.lastErrorStderr;
    knownIndexVersion = slot.knownIndexVersion;
    knownHeadOid = slot.knownHeadOid;
    hasKnownHeadOid = slot.hasKnownHeadOid;
    knownHeadKind = slot.knownHeadKind;
    knownOperationKind = slot.knownOperationKind;
    knownConflictCount = slot.knownConflictCount;
    requiresRefreshReview = slot.requiresRefreshReview;
    pendingLatestVersions =
      slot.pendingLatestVersions === null ? null : { ...slot.pendingLatestVersions };
    refreshedSnapshot = slot.refreshedSnapshot;
    snapshotAppliedForReview = slot.snapshotAppliedForReview;
    minRequiredStateVersion = slot.minRequiredStateVersion;
    minRequiredIndexVersion = slot.minRequiredIndexVersion;
  }

  function createCommitOperationId(targetRepoId: string): string {
    const commitOpSeq = allocateCommitOpSeq();
    const entropy = generateUniqueEntropy().slice(0, 8);
    return `op-commit-${targetRepoId}-${storeInstanceId}-${repoSwitchGeneration}-${commitOpSeq}-${entropy}`;
  }

  /** 签发全新的全局唯一 AI 流式请求身份（模块级单调序列 + 实例标识 + 随机熵，杜绝跨 store/跨窗口碰撞，P1-16） */
  function issueAiStreamIdentity(params: {
    repoId?: string;
    indexVersion: number;
    draftRevision?: number;
    commitMode?: AiCommitMode;
    baseOid?: string | null;
    windowId?: string;
  }): AiStreamIdentity | null {
    const targetRepoId = params.repoId ?? repoId;
    if (
      targetRepoId === null ||
      targetRepoId.trim().length === 0 ||
      !isFiniteNumber(params.indexVersion)
    ) {
      return null;
    }
    const targetRevision = params.draftRevision ?? draftRevision;
    if (!isFiniteNumber(targetRevision)) {
      return null;
    }
    const aiRequestSeq = allocateAiRequestSeq();
    const entropy = generateUniqueEntropy();
    const suffix = `${targetRepoId}-${storeInstanceId}-${repoSwitchGeneration}-${streamSessionGeneration + 1}-${aiRequestSeq}-${entropy}`;
    return {
      requestId: `ai-req-${suffix}`,
      operationId: `op-ai-${suffix}`,
      repoId: targetRepoId,
      indexVersion: params.indexVersion,
      draftRevision: targetRevision,
      ...(params.commitMode !== undefined ? { commitMode: params.commitMode } : {}),
      ...(params.baseOid !== undefined ? { baseOid: params.baseOid } : {}),
      ...(params.windowId !== undefined ? { windowId: params.windowId } : {}),
    };
  }

  /** 通知全部 AI 终态与取消生命周期监听方（驱动生产 Activity 协调器即时收口，10I P0-09） */
  function notifyAiLifecycleListeners(): void {
    if (aiLifecycleListeners.size === 0) {
      return;
    }
    for (const listener of [...aiLifecycleListeners]) {
      try {
        listener();
      } catch {
        // 隔离外部观测回调异常，避免破坏流式与取消状态机
      }
    }
  }

  /** 订阅 AI 生成终态与取消生命周期变更事件（返回幂等退订函数） */
  function subscribeAiLifecycle(listener: () => void): () => void {
    aiLifecycleListeners.add(listener);
    return () => {
      aiLifecycleListeners.delete(listener);
    };
  }

  /** 写入有界请求派发状态（uninvoked / in_flight / terminal） */
  function setRequestDispatchState(
    requestId: string,
    state: AiRequestDispatchState,
  ): void {
    setBoundedMapEntry(
      requestDispatchStates,
      requestId,
      state,
      maxRequestHistory,
      activeStream?.requestId ?? null,
    );
    if (activeStream?.requestId === requestId) {
      activeDispatchState = state;
    }
  }

  /** 为单个 requestId 写入有界唯一终态记录（FIFO 淘汰）；已存在终态时直接忽略以杜绝二次终态跳变 */
  function recordRequestTerminal(
    identity: AiStreamIdentity,
    terminal: AiStreamTerminalKind,
    reason: AiStreamCancelReason | null,
    error: AppError | null,
    seqOverride?: number,
    silent = false,
  ): boolean {
    if (requestTerminals.has(identity.requestId)) {
      return false;
    }
    const sanitizedError = sanitizeAiError(error);
    const record: AiStreamTerminalRecord = {
      requestId: identity.requestId,
      operationId: identity.operationId,
      repoId: identity.repoId,
      windowId: identity.windowId ?? activeStreamWindowId,
      indexVersion: identity.indexVersion,
      draftRevision: identity.draftRevision,
      commitMode: identity.commitMode ?? activeStreamCommitMode,
      baseOid:
        identity.baseOid !== undefined
          ? normalizeOid(identity.baseOid)
          : activeStreamBaseOid,
      terminal,
      reason,
      error: sanitizedError,
      lastSeq: seqOverride ?? lastSeq,
      terminalTransitionCount: 1,
    };
    setBoundedMapEntry(
      requestTerminals,
      identity.requestId,
      record,
      maxRequestHistory,
      activeStream?.requestId ?? null,
    );
    lastTerminalRecord = record;
    if (!silent) {
      notifyAiLifecycleListeners();
    }
    return true;
  }

  /** 推进单个 requestId 的取消生命周期并保持底层已确认终态单调不可逆（10E P0-06 / 10I P0-09） */
  function updateCancelLifecycle(
    event: AiCancelLifecycleEvent,
    silent = false,
  ): void {
    const existing = cancelLifecycles.get(event.requestId);
    if (
      existing !== undefined &&
      existing.phase === 'cancelled' &&
      (existing.backendConfirmed || existing.cancelledBeforeInvoke === true)
    ) {
      return;
    }
    const merged: AiCancelLifecycleEvent = {
      ...event,
      operationId: event.operationId ?? existing?.operationId ?? null,
      repoId: event.repoId ?? existing?.repoId ?? null,
      reason: event.reason ?? existing?.reason ?? null,
      localDiscarded: event.localDiscarded || (existing?.localDiscarded ?? false),
      backendConfirmed: event.backendConfirmed || (existing?.backendConfirmed ?? false),
      cancelledBeforeInvoke:
        event.cancelledBeforeInvoke ?? existing?.cancelledBeforeInvoke ?? false,
      dispatchState:
        event.dispatchState ??
        existing?.dispatchState ??
        requestDispatchStates.get(event.requestId),
    };
    setBoundedMapEntry(
      cancelLifecycles,
      merged.requestId,
      merged,
      maxRequestHistory,
      activeStream?.requestId ?? null,
    );
    lastCancelLifecycle = merged;
    cancelLifecycleVersion += 1;
    if (!silent) {
      notifyAiLifecycleListeners();
    }
  }

  /** 当某个失败取消请求最终解决或后端已到达真实终态后，清理该请求的陈旧取消失败态 */
  function refreshRemainingCancelError(resolvedRequestId: string): void {
    if (lastCancelErrorRequestId !== resolvedRequestId) {
      return;
    }
    let nextFailed: AiCancelStatusRecord | null = null;
    for (const record of cancelStatuses.values()) {
      if (record.status === 'failed' && record.error !== null) {
        nextFailed = record;
      }
    }
    if (nextFailed !== null) {
      lastCancelError = nextFailed.error;
      lastCancelErrorRequestId = nextFailed.requestId;
    } else {
      lastCancelError = null;
      lastCancelErrorRequestId = null;
    }
  }

  /** 释放并从活跃映射摘除已进入终态的传输会话（确保 Channel 与宽限定时器零泄漏） */
  function releaseTrackedSession(
    requestId: string,
    disposeChannel = true,
  ): TrackedAiRequestSession | null {
    const session = trackedSessions.get(requestId) ?? null;
    if (session === null) {
      setRequestDispatchState(requestId, 'terminal');
      return null;
    }
    clearSessionTerminalGraceTimer(session);
    session.dispatchState = 'terminal';
    setRequestDispatchState(requestId, 'terminal');
    trackedSessions.delete(requestId);
    if (activeSession === session) {
      activeSession = null;
    }
    const ch = session.channel;
    session.channel = null;
    if (activeChannel === ch) {
      activeChannel = null;
    }
    if (disposeChannel && ch !== null && !ch.isDisposed) {
      ch.dispose();
    }
    return session;
  }

  /**
   * 收口处于 `in_flight` 且已开启 `discardPreview` 的取消竞态请求（10I P0-09）：
   * - 绝不覆盖用户草稿或新会话预览；
   * - 释放持续监听终态帧的 Channel、清理陈旧取消失败态、写入唯一真实终态并通知生产 Activity 协调器收口。
   */
  function settleDiscardedInFlightSession(
    session: TrackedAiRequestSession,
    terminal: AiStreamTerminalKind,
    reason: AiStreamCancelReason | null,
    error: AppError | null,
  ): void {
    const reqId = session.identity.requestId;
    if (session.dispatchState === 'terminal' || requestTerminals.has(reqId)) {
      return;
    }

    releaseTrackedSession(reqId, true);

    if (activeTransportRequestId === reqId) {
      activeTransportInFlight = false;
      activeTransport = null;
      activeTransportRequestId = null;
    }

    failedCancelTransports.delete(reqId);
    const prevCancelStatus = cancelStatuses.get(reqId);
    if (prevCancelStatus !== undefined && prevCancelStatus.status === 'failed') {
      const resolvedRecord: AiCancelStatusRecord = {
        ...prevCancelStatus,
        status: 'succeeded',
        error: null,
      };
      setBoundedMapEntry(
        cancelStatuses,
        reqId,
        resolvedRecord,
        maxRequestHistory,
        activeStream?.requestId ?? null,
      );
      if (lastCancelRecord?.requestId === reqId) {
        lastCancelRecord = resolvedRecord;
      }
    }
    refreshRemainingCancelError(reqId);

    // 先写入唯一终态记录，再更新取消生命周期，最后统一通知监听方，确保回调读取到完整一致的终态
    recordRequestTerminal(session.identity, terminal, reason, error, session.lastSeq, true);

    if (terminal === 'cancelled') {
      addBoundedSetEntry(
        succeededCancelRequestIds,
        reqId,
        maxRequestHistory,
        activeStream?.requestId ?? null,
      );
      updateCancelLifecycle(
        {
          requestId: reqId,
          operationId: session.identity.operationId,
          repoId: session.identity.repoId,
          windowId: session.windowId,
          phase: 'cancelled',
          reason: reason ?? session.cancelReason ?? 'user_cancel',
          localDiscarded: true,
          backendConfirmed: true,
          cancelledBeforeInvoke: false,
          dispatchState: 'terminal',
          attempts: cancelStatuses.get(reqId)?.attempts ?? 0,
          error: null,
        },
        true,
      );
    } else {
      updateCancelLifecycle(
        {
          requestId: reqId,
          operationId: session.identity.operationId,
          repoId: session.identity.repoId,
          windowId: session.windowId,
          phase: 'local_discarded',
          reason: session.cancelReason ?? 'user_cancel',
          localDiscarded: true,
          backendConfirmed: false,
          cancelledBeforeInvoke: false,
          dispatchState: 'terminal',
          attempts: cancelStatuses.get(reqId)?.attempts ?? 0,
          error: null,
        },
        true,
      );
    }

    notifyAiLifecycleListeners();
    session.finalizeDone(terminal, reason, error);
  }

  /** 处理 `in_flight` 取消后在开放 Channel 上继续接收的帧：丢弃预览增量，仅收口真实终态帧（10I P0-09） */
  function handleDiscardedInFlightFrame(
    session: TrackedAiRequestSession,
    frame: IpcStreamFrame,
  ): boolean {
    if (
      session.dispatchState !== 'in_flight' ||
      requestTerminals.has(session.identity.requestId)
    ) {
      return false;
    }
    if (!isIpcStreamFrame(frame)) {
      return false;
    }
    const frameRequestId =
      frame.kind === 'progress' ? (frame.requestId ?? null) : frame.requestId;
    if (
      frameRequestId !== session.identity.requestId ||
      frame.operationId !== session.identity.operationId
    ) {
      return false;
    }
    if (frame.seq <= session.lastSeq) {
      return false;
    }
    session.lastSeq = frame.seq;

    // 已开启 discardPreview：严禁再更新草稿或流式预览文本
    if (frame.kind === 'progress' || frame.kind === 'delta') {
      return false;
    }

    if (frame.kind === 'completed') {
      settleDiscardedInFlightSession(session, 'completed', null, null);
      return true;
    }
    if (frame.kind === 'failed') {
      settleDiscardedInFlightSession(
        session,
        'failed',
        null,
        normalizeAndSanitizeError(frame.error),
      );
      return true;
    }
    if (frame.kind === 'cancelled') {
      settleDiscardedInFlightSession(
        session,
        'cancelled',
        session.cancelReason ?? 'user_cancel',
        null,
      );
      return true;
    }
    return false;
  }

  /**
   * 按 requestId 调用底层 aiCancelGeneration（10E P0-05 / P0-06 / P2-05 / 10I P0-09）：
   * - 清晰推进 cancelling -> cancelled（底层确认）或 cancel_failed（保留失败 requestId 与重试能力）；
   * - 仅对 `in_flight` 请求调用底层取消；取消成功或后端已先到达终态时安全释放开放 Channel 并通知生产回调收口；
   * - 同 requestId 并发在途去重，已成功取消则幂等返回；取消失败绝不静默吞错或伪造已取消。
   */
  function requestBackendCancel(
    targetRequestId: string,
    transport: AiGenerationTransport | null,
    meta?: {
      operationId?: string | null;
      repoId?: string | null;
      windowId?: string;
      reason?: AiStreamCancelReason | null;
      onCancelError?: AiCancelErrorCallback | null;
    },
  ): Promise<AiCancelRetryResult> {
    const trimmedId = targetRequestId.trim();
    if (transport === null || trimmedId.length === 0) {
      return Promise.resolve({
        ok: false,
        requestId: trimmedId.length > 0 ? trimmedId : null,
        operationId: meta?.operationId ?? null,
        status: 'not_found',
        attempts: 0,
        error: null,
        phase: trimmedId.length > 0 ? 'local_discarded' : 'none',
        backendConfirmed: false,
      });
    }

    if (succeededCancelRequestIds.has(trimmedId)) {
      const existing = cancelStatuses.get(trimmedId);
      const boundOp = meta?.operationId ?? existing?.operationId ?? null;
      return Promise.resolve({
        ok: true,
        requestId: trimmedId,
        operationId: boundOp,
        status: 'succeeded',
        attempts: existing?.attempts ?? 1,
        error: null,
        phase: 'cancelled',
        backendConfirmed: true,
        dispatchState: 'terminal',
      });
    }

    const alreadyTerminal = requestTerminals.get(trimmedId);
    if (alreadyTerminal !== undefined) {
      const existing = cancelStatuses.get(trimmedId);
      const boundOp =
        meta?.operationId ?? existing?.operationId ?? alreadyTerminal.operationId;
      const isCancelledTerminal = alreadyTerminal.terminal === 'cancelled';
      return Promise.resolve({
        ok: true,
        requestId: trimmedId,
        operationId: boundOp,
        status: 'succeeded',
        attempts: existing?.attempts ?? 0,
        error: null,
        phase: isCancelledTerminal ? 'cancelled' : 'local_discarded',
        backendConfirmed: isCancelledTerminal,
        dispatchState: 'terminal',
      });
    }

    const inFlight = inFlightBackendCancelPromises.get(trimmedId);
    if (inFlight !== undefined) {
      return inFlight;
    }

    const prevStatus = cancelStatuses.get(trimmedId);
    const prevLifecycle = cancelLifecycles.get(trimmedId);
    const nextAttempts = (prevStatus?.attempts ?? 0) + 1;
    const boundOperationId =
      meta?.operationId ?? prevStatus?.operationId ?? prevLifecycle?.operationId ?? null;
    const boundRepoId =
      meta?.repoId ?? prevStatus?.repoId ?? prevLifecycle?.repoId ?? repoId;
    const boundWindowId =
      meta?.windowId ?? prevStatus?.windowId ?? prevLifecycle?.windowId ?? windowId;
    const boundReason = meta?.reason ?? prevLifecycle?.reason ?? 'user_cancel';
    const errorCallback = meta?.onCancelError ?? onCancelErrorStream ?? defaultOnCancelError;

    const inFlightRecord: AiCancelStatusRecord = {
      requestId: trimmedId,
      operationId: boundOperationId,
      repoId: boundRepoId,
      windowId: boundWindowId,
      status: 'in_flight',
      attempts: nextAttempts,
      error: null,
    };
    setBoundedMapEntry(
      cancelStatuses,
      trimmedId,
      inFlightRecord,
      maxRequestHistory,
      activeStream?.requestId ?? null,
    );
    lastCancelRecord = inFlightRecord;
    updateCancelLifecycle({
      requestId: trimmedId,
      operationId: boundOperationId,
      repoId: boundRepoId,
      windowId: boundWindowId,
      phase: 'cancelling',
      reason: boundReason,
      localDiscarded: true,
      backendConfirmed: false,
      cancelledBeforeInvoke: false,
      dispatchState: requestDispatchStates.get(trimmedId) ?? 'in_flight',
      attempts: nextAttempts,
      error: null,
    });

    const handleCancelSucceeded = (): AiCancelRetryResult => {
      const existingTerminal = requestTerminals.get(trimmedId);
      if (existingTerminal !== undefined && existingTerminal.terminal !== 'cancelled') {
        releaseTrackedSession(trimmedId, true);
        failedCancelTransports.delete(trimmedId);
        refreshRemainingCancelError(trimmedId);
        return {
          ok: true,
          requestId: trimmedId,
          operationId: boundOperationId ?? existingTerminal.operationId,
          status: 'succeeded',
          attempts: nextAttempts,
          error: null,
          phase: 'local_discarded',
          backendConfirmed: false,
          dispatchState: 'terminal',
        };
      }

      const settledSession = releaseTrackedSession(trimmedId, true);
      if (activeTransportRequestId === trimmedId) {
        activeTransportInFlight = false;
        activeTransport = null;
        activeTransportRequestId = null;
      }

      addBoundedSetEntry(
        succeededCancelRequestIds,
        trimmedId,
        maxRequestHistory,
        activeStream?.requestId ?? null,
      );
      failedCancelTransports.delete(trimmedId);
      const okRecord: AiCancelStatusRecord = {
        requestId: trimmedId,
        operationId: boundOperationId,
        repoId: boundRepoId,
        windowId: boundWindowId,
        status: 'succeeded',
        attempts: nextAttempts,
        error: null,
      };
      setBoundedMapEntry(
        cancelStatuses,
        trimmedId,
        okRecord,
        maxRequestHistory,
        activeStream?.requestId ?? null,
      );
      lastCancelRecord = okRecord;
      if (settledSession !== null) {
        recordRequestTerminal(
          settledSession.identity,
          'cancelled',
          boundReason,
          null,
          settledSession.lastSeq,
          true,
        );
      }
      updateCancelLifecycle(
        {
          requestId: trimmedId,
          operationId: boundOperationId,
          repoId: boundRepoId,
          windowId: boundWindowId,
          phase: 'cancelled',
          reason: boundReason,
          localDiscarded: true,
          backendConfirmed: true,
          cancelledBeforeInvoke: false,
          dispatchState: 'terminal',
          attempts: nextAttempts,
          error: null,
        },
        true,
      );
      refreshRemainingCancelError(trimmedId);
      notifyAiLifecycleListeners();
      settledSession?.finalizeDone('cancelled', boundReason, null);
      return {
        ok: true,
        requestId: trimmedId,
        operationId: boundOperationId,
        status: 'succeeded',
        attempts: nextAttempts,
        error: null,
        phase: 'cancelled',
        backendConfirmed: true,
        dispatchState: 'terminal',
      };
    };

    const handleCancelFailed = (err: unknown): AiCancelRetryResult => {
      // 10I P0-09 竞态闭环：若取消 IPC 返回失败前，开放 Channel 已收到后端真实终态（Completed/Failed/Cancelled），
      // 则该请求已经按真实终态收口，严禁覆盖为 cancel_failed 导致陈旧重试错误滞留。
      const existingTerminal = requestTerminals.get(trimmedId);
      if (existingTerminal !== undefined) {
        releaseTrackedSession(trimmedId, true);
        failedCancelTransports.delete(trimmedId);
        const resolvedRecord: AiCancelStatusRecord = {
          requestId: trimmedId,
          operationId: boundOperationId ?? existingTerminal.operationId,
          repoId: boundRepoId,
          windowId: boundWindowId,
          status: 'succeeded',
          attempts: nextAttempts,
          error: null,
        };
        setBoundedMapEntry(
          cancelStatuses,
          trimmedId,
          resolvedRecord,
          maxRequestHistory,
          activeStream?.requestId ?? null,
        );
        lastCancelRecord = resolvedRecord;
        refreshRemainingCancelError(trimmedId);
        const isCancelledTerminal = existingTerminal.terminal === 'cancelled';
        return {
          ok: true,
          requestId: trimmedId,
          operationId: boundOperationId ?? existingTerminal.operationId,
          status: 'succeeded',
          attempts: nextAttempts,
          error: null,
          phase: isCancelledTerminal ? 'cancelled' : 'local_discarded',
          backendConfirmed: isCancelledTerminal,
          dispatchState: 'terminal',
        };
      }

      const sanitizedErr = normalizeAndSanitizeError(err);
      setBoundedMapEntry(
        failedCancelTransports,
        trimmedId,
        transport,
        maxRequestHistory,
        activeStream?.requestId ?? null,
      );
      const failRecord: AiCancelStatusRecord = {
        requestId: trimmedId,
        operationId: boundOperationId,
        repoId: boundRepoId,
        windowId: boundWindowId,
        status: 'failed',
        attempts: nextAttempts,
        error: sanitizedErr,
      };
      setBoundedMapEntry(
        cancelStatuses,
        trimmedId,
        failRecord,
        maxRequestHistory,
        activeStream?.requestId ?? null,
      );
      lastCancelRecord = failRecord;
      lastCancelError = sanitizedErr;
      lastCancelErrorRequestId = trimmedId;
      updateCancelLifecycle({
        requestId: trimmedId,
        operationId: boundOperationId,
        repoId: boundRepoId,
        windowId: boundWindowId,
        phase: 'cancel_failed',
        reason: boundReason,
        localDiscarded: true,
        backendConfirmed: false,
        cancelledBeforeInvoke: false,
        dispatchState: requestDispatchStates.get(trimmedId) ?? 'in_flight',
        attempts: nextAttempts,
        error: sanitizedErr,
      });
      try {
        errorCallback?.(
          {
            requestId: trimmedId,
            operationId: boundOperationId,
            repoId: boundRepoId,
            windowId: boundWindowId,
          },
          sanitizedErr,
        );
      } catch {
        // 隔离外部观测回调异常，避免破坏取消状态机
      }
      return {
        ok: false,
        requestId: trimmedId,
        operationId: boundOperationId,
        status: 'failed',
        attempts: nextAttempts,
        error: sanitizedErr,
        phase: 'cancel_failed',
        backendConfirmed: false,
        dispatchState: requestDispatchStates.get(trimmedId) ?? 'in_flight',
      };
    };

    let cancelPromise: Promise<AiCancelRetryResult>;
    try {
      const invoked = transport.cancelGeneration(trimmedId);
      cancelPromise = Promise.resolve(invoked)
        .then(handleCancelSucceeded)
        .catch(handleCancelFailed);
    } catch (err) {
      cancelPromise = Promise.resolve(handleCancelFailed(err));
    }

    inFlightBackendCancelPromises.set(trimmedId, cancelPromise);
    void cancelPromise.finally(() => {
      if (inFlightBackendCancelPromises.get(trimmedId) === cancelPromise) {
        inFlightBackendCancelPromises.delete(trimmedId);
      }
    });

    return cancelPromise;
  }

  /** 按字段恢复未手改的原稿（P0-07：手改字段始终保留，未手改字段完整恢复用户原稿） */
  function restorePreGenerationDraftFields(options?: { forceUneditedOnly?: boolean }): void {
    const snapshot = preGenerationDraft;
    preGenerationDraft = null;
    const hadDirectApplied = directAppliedFields;
    directAppliedFields = { subject: false, body: false };
    if (snapshot === null) {
      return;
    }

    const restoreSubject =
      !manuallyEditedFields.subject &&
      (options?.forceUneditedOnly === true
        ? hadDirectApplied.subject || subject !== snapshot.subject
        : draftRevision === snapshot.draftRevision);
    const restoreBody =
      !manuallyEditedFields.body &&
      (options?.forceUneditedOnly === true
        ? hadDirectApplied.body || body !== snapshot.body
        : draftRevision === snapshot.draftRevision);

    let changed = false;
    if (restoreSubject && subject !== snapshot.subject) {
      subject = snapshot.subject;
      changed = true;
    }
    if (restoreBody && body !== snapshot.body) {
      body = snapshot.body;
      changed = true;
    }
    if (changed) {
      persistCurrentSlot();
    }
  }

  /**
   * 判定指定请求是否已进入取消失败/取消在途/取消已确认或已终态，从而禁止非显式重试路径静默重发底层取消：
   * 显式重试仅经 `retryCancelAiGeneration` 或 `stopAiGeneration(reason, { retryFailed: true })` 触发。
   */
  function shouldSkipImplicitBackendCancel(targetRequestId: string): boolean {
    if (
      succeededCancelRequestIds.has(targetRequestId) ||
      inFlightBackendCancelPromises.has(targetRequestId) ||
      requestTerminals.has(targetRequestId)
    ) {
      return true;
    }
    return cancelStatuses.has(targetRequestId);
  }

  /**
   * 中止当前进行中的 AI 流（10I P0-09 取消竞态闭环）：
   * - `uninvoked`（尚未发出底层 invoke）：直接本地收口为已取消终态、释放 Channel 且绝不无谓调用后端取消，立即通知 Activity 收口；
   * - `in_flight`（已发出底层 invoke）：仅置 `discardPreview = true` 停止更新草稿与预览，保持 Channel 开放直至收到真实终态帧或后端 `ai_cancel_generation` 确认取消；
   * - 无传输层的纯本地流会话：本地废弃并保留原草稿。
   */
  function terminateActiveStream(reason: AiStreamCancelReason): void {
    const prevIdentity = activeStream;
    const cancelCb = onCancelStream;
    const cancelErrCb = onCancelErrorStream;
    const finalizeCb = activeFinalizeCallback;
    const channelToCancel = activeChannel;
    const transportForCancel = activeTransport;
    const prevWindowId = activeStreamWindowId;
    const wasStreaming = streamPhase === 'streaming' && !terminalSeen;
    const trackedSession =
      prevIdentity !== null ? (trackedSessions.get(prevIdentity.requestId) ?? null) : null;
    const wasTransportInFlight =
      trackedSession !== null
        ? trackedSession.dispatchState === 'in_flight'
        : activeTransportInFlight;

    onCancelStream = null;
    onCancelErrorStream = null;
    activeFinalizeCallback = null;
    activeStreamSessionGen = 0;

    if (wasStreaming) {
      if (reason === 'manual_edit') {
        // P0-07：单字段手改时保留手改字段，并立即恢复另一未被手改字段的原稿
        restorePreGenerationDraftFields({ forceUneditedOnly: true });
      } else if (reason === 'adopted' || reason === 'committed') {
        preGenerationDraft = null;
        directAppliedFields = { subject: false, body: false };
      } else {
        restorePreGenerationDraftFields();
      }

      streamPhase = 'cancelled';
      terminalSeen = true;
      discardPreview = true;
      previewInvalidated = true;
      previewInvalidReason = reason;
      streamProgressMessage = null;
      if (reason === 'manual_edit') {
        cancelledByManualEdit = true;
      }

      // 分支 A：已由 startAiGeneration 创建但尚未发出底层 invoke（uninvoked）-> 直接本地收口，不发后端取消
      if (trackedSession !== null && trackedSession.dispatchState === 'uninvoked') {
        clearSessionTerminalGraceTimer(trackedSession);
        trackedSession.discardPreview = true;
        trackedSession.cancelReason = reason;
        trackedSession.dispatchState = 'terminal';
        setRequestDispatchState(trackedSession.identity.requestId, 'terminal');
        trackedSessions.delete(trackedSession.identity.requestId);
        if (activeSession === trackedSession) {
          activeSession = null;
        }
        const uninvokedCh = trackedSession.channel ?? channelToCancel;
        trackedSession.channel = null;
        activeChannel = null;
        activeTransport = null;
        activeTransportRequestId = null;
        activeTransportInFlight = false;
        if (uninvokedCh !== null && !uninvokedCh.isCancelled) {
          uninvokedCh.cancel();
        }

        recordRequestTerminal(
          trackedSession.identity,
          'cancelled',
          reason,
          null,
          trackedSession.lastSeq,
          true,
        );
        updateCancelLifecycle(
          {
            requestId: trackedSession.identity.requestId,
            operationId: trackedSession.identity.operationId,
            repoId: trackedSession.identity.repoId,
            windowId: prevWindowId,
            phase: 'cancelled',
            reason,
            localDiscarded: true,
            backendConfirmed: false,
            cancelledBeforeInvoke: true,
            dispatchState: 'uninvoked',
            attempts: 0,
            error: null,
          },
          true,
        );
        notifyAiLifecycleListeners();
        trackedSession.finalizeDone('cancelled', reason, null);
        if (cancelCb !== null) {
          void cancelCb(trackedSession.identity, reason);
        }
        return;
      }

      // 分支 B：底层 invoke 已发出（in_flight）-> 立即清理终态宽限定时器并停止更新草稿/预览，保持 Channel 开放等待后端真实终态或取消确认
      if (trackedSession !== null && trackedSession.dispatchState === 'in_flight') {
        clearSessionTerminalGraceTimer(trackedSession);
        trackedSession.discardPreview = true;
        trackedSession.cancelReason = reason;
        activeChannel = null;
        activeSession = null;

        updateCancelLifecycle({
          requestId: trackedSession.identity.requestId,
          operationId: trackedSession.identity.operationId,
          repoId: trackedSession.identity.repoId,
          windowId: prevWindowId,
          phase: 'local_discarded',
          reason,
          localDiscarded: true,
          backendConfirmed: false,
          cancelledBeforeInvoke: false,
          dispatchState: 'in_flight',
          attempts: 0,
          error: null,
        });

        void requestBackendCancel(
          trackedSession.identity.requestId,
          trackedSession.transport,
          {
            operationId: trackedSession.identity.operationId,
            repoId: trackedSession.identity.repoId,
            windowId: prevWindowId,
            reason,
            onCancelError: cancelErrCb ?? trackedSession.onCancelError,
          },
        );

        if (cancelCb !== null) {
          void cancelCb(trackedSession.identity, reason);
        }
        return;
      }

      // 分支 C：无底层传输层的纯本地流会话（beginAiStream）-> 取消通道并本地废弃
      activeChannel = null;
      activeTransport = null;
      activeTransportRequestId = null;
      activeTransportInFlight = false;
      activeSession = null;
      if (channelToCancel !== null && !channelToCancel.isCancelled) {
        channelToCancel.cancel();
      }

      if (prevIdentity !== null) {
        setRequestDispatchState(prevIdentity.requestId, 'terminal');
        recordRequestTerminal(prevIdentity, 'cancelled', reason, null, lastSeq, true);
        updateCancelLifecycle(
          {
            requestId: prevIdentity.requestId,
            operationId: prevIdentity.operationId,
            repoId: prevIdentity.repoId,
            windowId: prevWindowId,
            phase: 'local_discarded',
            reason,
            localDiscarded: true,
            backendConfirmed: false,
            cancelledBeforeInvoke: true,
            dispatchState: 'uninvoked',
            attempts: 0,
            error: null,
          },
          true,
        );
        notifyAiLifecycleListeners();
      }

      finalizeCb?.('cancelled', reason, null);

      if (prevIdentity !== null && cancelCb !== null) {
        void cancelCb(prevIdentity, reason);
      }
    } else if (wasTransportInFlight && prevIdentity !== null) {
      // 末帧竞争保护：若本地已标终态但底层仍在途且此前未发起过底层取消，则发起一次清理；
      // 若此前取消已失败/在途/确认，严禁隐式自动重发，仅允许显式 retryFailed / retryCancelAiGeneration 重试。
      if (trackedSession !== null) {
        clearSessionTerminalGraceTimer(trackedSession);
        trackedSession.discardPreview = true;
        trackedSession.cancelReason = reason;
      }
      if (!shouldSkipImplicitBackendCancel(prevIdentity.requestId)) {
        void requestBackendCancel(
          prevIdentity.requestId,
          trackedSession?.transport ?? transportForCancel,
          {
            operationId: prevIdentity.operationId,
            repoId: prevIdentity.repoId,
            windowId: prevWindowId,
            reason,
            onCancelError: cancelErrCb ?? trackedSession?.onCancelError,
          },
        );
      }
    } else {
      activeChannel = null;
      activeTransport = null;
      activeTransportRequestId = null;
      activeTransportInFlight = false;
      activeSession = null;
      if (channelToCancel !== null && !channelToCancel.isCancelled) {
        channelToCancel.cancel();
      }
    }
  }

  /** 将已存在的 AI 预览标记为失效（禁止后续采纳，不修改用户草稿） */
  function invalidateExistingPreview(reason: AiStreamCancelReason): void {
    if (streamPhase === 'streaming') {
      terminateActiveStream(reason);
      return;
    }
    if (activeStream !== null || streamPhase !== 'idle' || streamBuffer.length > 0) {
      const tracked =
        activeStream !== null ? (trackedSessions.get(activeStream.requestId) ?? null) : null;
      if (tracked !== null && tracked.dispatchState === 'in_flight') {
        clearSessionTerminalGraceTimer(tracked);
        tracked.discardPreview = true;
        tracked.cancelReason = reason;
        if (!shouldSkipImplicitBackendCancel(activeStream!.requestId)) {
          void requestBackendCancel(activeStream!.requestId, tracked.transport, {
            operationId: activeStream!.operationId,
            repoId: activeStream!.repoId,
            windowId: activeStreamWindowId,
            reason,
            onCancelError: onCancelErrorStream ?? tracked.onCancelError,
          });
        }
      } else if (activeTransportInFlight && activeStream !== null) {
        if (!shouldSkipImplicitBackendCancel(activeStream.requestId)) {
          void requestBackendCancel(activeStream.requestId, activeTransport, {
            operationId: activeStream.operationId,
            repoId: activeStream.repoId,
            windowId: activeStreamWindowId,
            reason,
            onCancelError: onCancelErrorStream,
          });
        }
        activeTransportInFlight = false;
        activeTransport = null;
        activeTransportRequestId = null;
      }
      if (activeChannel !== null && !activeChannel.isDisposed) {
        const keepOpenForTracked =
          tracked !== null &&
          tracked.dispatchState === 'in_flight' &&
          tracked.channel === activeChannel;
        if (!keepOpenForTracked) {
          activeChannel.dispose();
        }
        activeChannel = null;
      }
      terminalSeen = true;
      activeStreamSessionGen = 0;
      previewInvalidated = true;
      previewInvalidReason = reason;
      streamProgressMessage = null;
      onCancelStream = null;
      onCancelErrorStream = null;
      activeFinalizeCallback = null;
    }
  }

  /** 清空全部 AI 流式预览状态（不触碰用户草稿；不提前关闭仍在等待后端真实终态帧的 in_flight 取消 Channel） */
  function clearPreviewState(): void {
    if (activeChannel !== null && !activeChannel.isDisposed) {
      const keepOpenForTracked =
        activeStream !== null &&
        trackedSessions.get(activeStream.requestId)?.dispatchState === 'in_flight' &&
        trackedSessions.get(activeStream.requestId)?.channel === activeChannel;
      if (!keepOpenForTracked) {
        activeChannel.dispose();
      }
    }
    streamPhase = 'idle';
    activeStream = null;
    activeRequest = null;
    streamBuffer = '';
    previewSubject = '';
    previewBody = '';
    lastSeq = 0;
    terminalSeen = false;
    discardPreview = false;
    activeDispatchState = null;
    streamError = null;
    streamProgressMessage = null;
    cancelledByManualEdit = false;
    previewInvalidated = false;
    previewInvalidReason = null;
    activeStreamAmend = amend;
    activeStreamCommitMode = amend ? 'amend' : 'normal';
    activeStreamBaseOid = null;
    activeStreamHasBaseOid = false;
    activeStreamHeadOid = null;
    activeStreamHasHeadOid = false;
    activeStreamWindowId = windowId;
    preGenerationDraft = null;
    manuallyEditedFields = { subject: false, body: false };
    directAppliedFields = { subject: false, body: false };
    activeApplyMode = 'preview';
    activeChannel = null;
    activeTransport = null;
    activeTransportRequestId = null;
    activeTransportInFlight = false;
    activeSession = null;
    activeFinalizeCallback = null;
    activeStreamSessionGen = 0;
    onCancelStream = null;
    onCancelErrorStream = null;
  }

  /** 更新提交标题（完整保留原文绝不截断，递增草稿修订号；按字段独立记录 Amend 标题修改，R1-P1-02） */
  function setSubject(value: string): void {
    subject = value;
    draftRevision += 1;
    if (amend) {
      amendDraftModifiedFields = { ...amendDraftModifiedFields, subject: true };
    }
    manuallyEditedFields = { ...manuallyEditedFields, subject: true };
    if (streamPhase === 'streaming') {
      terminateActiveStream('manual_edit');
    } else {
      preGenerationDraft = null;
      directAppliedFields = { subject: false, body: false };
      if (activeStream !== null || streamPhase === 'completed') {
        invalidateExistingPreview('manual_edit');
      }
    }
    persistCurrentSlot();
  }

  /** 更新提交正文（完整保留原文绝不截断，递增草稿修订号；按字段独立记录 Amend 正文修改，R1-P1-02） */
  function setBody(value: string): void {
    body = value;
    draftRevision += 1;
    if (amend) {
      amendDraftModifiedFields = { ...amendDraftModifiedFields, body: true };
    }
    manuallyEditedFields = { ...manuallyEditedFields, body: true };
    if (streamPhase === 'streaming') {
      terminateActiveStream('manual_edit');
    } else {
      preGenerationDraft = null;
      directAppliedFields = { subject: false, body: false };
      if (activeStream !== null || streamPhase === 'completed') {
        invalidateExistingPreview('manual_edit');
      }
    }
    persistCurrentSlot();
  }

  /** 原子更新标题与/或正文（绝不截断，按字段记录手改并在单字段编辑时保留另一未手改字段原稿，R1-P1-02） */
  function updateDraft(patch: DraftUpdatePatch): void {
    if (patch.subject === undefined && patch.body === undefined) {
      return;
    }
    const nextEdited: AiManuallyEditedFields = { ...manuallyEditedFields };
    if (patch.subject !== undefined) {
      subject = patch.subject;
      nextEdited.subject = true;
    }
    if (patch.body !== undefined) {
      body = patch.body;
      nextEdited.body = true;
    }
    manuallyEditedFields = nextEdited;
    draftRevision += 1;
    if (amend) {
      amendDraftModifiedFields = {
        subject: amendDraftModifiedFields.subject || patch.subject !== undefined,
        body: amendDraftModifiedFields.body || patch.body !== undefined,
      };
    }
    if (streamPhase === 'streaming') {
      terminateActiveStream('manual_edit');
    } else {
      preGenerationDraft = null;
      directAppliedFields = { subject: false, body: false };
      if (activeStream !== null || streamPhase === 'completed') {
        invalidateExistingPreview('manual_edit');
      }
    }
    persistCurrentSlot();
  }

  /** 切换 `--no-verify` 跳过客户端可跳过钩子标志（按仓库槽独立隔离） */
  function setNoVerify(value: boolean): void {
    noVerify = value;
    persistCurrentSlot();
  }

  /** 解析当前可用的 Amend 基准加载器（未注入且非 Tauri/IPC 适配器环境时返回 null，保持既有无头单测零回归） */
  function resolveAmendBaselineLoader(
    override?: AmendBaselineLoader,
  ): AmendBaselineLoader | null {
    return (
      override ??
      defaultAmendBaselineLoader ??
      (isTauriRuntime() || getIpcTransportAdapter() !== null
        ? invokeRepoGetAmendBaseline
        : null)
    );
  }

  /** 清除最近一次 Amend 基准加载错误提示 */
  function clearAmendBaselineError(): void {
    amendBaselineError = null;
    persistCurrentSlot();
  }

  /** 从普通原稿备份恢复草稿并退出 Amend 模式（加载失败回滚时保留用户在加载期间的新编辑，R1-P1-02） */
  function restorePreAmendDraftAndResetFields(options?: {
    preserveBaseline?: AmendBaselineState | null;
    preserveError?: AppError | null;
    preserveEditedDuringLoad?: boolean;
  }): void {
    const backup = preAmendDraft;
    const prevModified: AmendDraftModifiedFields = { ...amendDraftModifiedFields };
    amend = false;
    amendBaselineLoading = false;
    amendBaselineApplied = false;
    amendDraftModifiedFields = { subject: false, body: false };
    amendTargetConfirmationRequired = false;
    amendDriftedFromHeadOid = null;
    preAmendDraft = null;
    amendBaseline = options?.preserveBaseline ?? null;
    amendBaselineError = options?.preserveError ?? null;

    if (backup !== null) {
      const nextSubject =
        options?.preserveEditedDuringLoad === true && prevModified.subject
          ? subject
          : backup.subject;
      const nextBody =
        options?.preserveEditedDuringLoad === true && prevModified.body
          ? body
          : backup.body;
      const changed = subject !== nextSubject || body !== nextBody;
      subject = nextSubject;
      body = nextBody;
      if (changed) {
        draftRevision += 1;
      }
    }
    persistCurrentSlot();
  }

  /** 将前端已知的自定义跟踪引用映射已推送判定合并到后端返回的 AmendBaselineState（R1-P2-05） */
  function reconcileBaselineWithKnownRefs(
    derived: AmendBaselineState,
    targetRepoId: string,
  ): AmendBaselineState {
    if (latestRepoRefs === null || latestRepoRefs.repoId !== targetRepoId) {
      return derived;
    }
    const refsEval = evaluateAmendPushedRiskFromRefs(
      latestRepoRefs,
      derived.headOid,
    );
    if (refsEval.determined && refsEval.usedCustomTrackingRef) {
      return applyPushedRiskToAmendBaseline(
        derived,
        refsEval.isPushedToUpstream,
        refsEval.upstreamRef,
      );
    }
    return derived;
  }

  /**
   * 异步拉取当前仓库的 Amend 基准信息（带单调请求序号、切仓代际及 `(repoId, headOid)` 三重竞态保护）：
   * - 迟到响应在取消 Amend、切换仓库、HEAD 漂移或被更新请求取代后一律静默丢弃（`stale: true`）；
   * - 成功且 `hasHead && canAmend` 时，按字段独立判断（R1-P1-02）：仅对加载期间未被用户手改的字段执行回填，杜绝单字段编辑时把旧普通草稿的另一字段混入 Amend；
   * - 若处于 HEAD 漂移后的目标重新加载（`preserveUserDraft: true`），保留用户已有编辑且保持 `amendTargetConfirmationRequired = true` 直至用户显式确认目标（R1-P1-01）；
   * - 遇到 Unborn HEAD、`!canAmend` 或 IPC 失败时，退出 Amend 并保留用户在加载期间的新编辑，同时保留脱敏错误供 UI 提示。
   */
  async function fetchAndApplyAmendBaseline(
    loader: AmendBaselineLoader,
    targetRepoId: string,
    revertOnFailure: boolean,
    fetchOptions?: {
      preserveUserDraft?: boolean;
      keepConfirmationRequired?: boolean;
    },
  ): Promise<AmendToggleResult> {
    const capturedReqSeq = (amendBaselineRequestSeq += 1);
    amendRiskReverifySeq += 1;
    const capturedRepoGen = repoSwitchGeneration;
    const capturedHasHeadOid = hasKnownHeadOid;
    const capturedHeadOid = knownHeadOid;

    amendBaselineAttempted = true;
    lastAmendBaselineLoaders.set(targetRepoId, loader);
    amendBaselineLoading = true;
    amendBaselineError = null;
    persistCurrentSlot();

    try {
      const response = await loader({ repoId: targetRepoId });

      // 三重竞态护栏：序号、切仓/仓库归属、仍处于 Amend 模式，以及响应归属与 HEAD OID 一致性
      if (
        disposed ||
        capturedReqSeq !== amendBaselineRequestSeq ||
        capturedRepoGen !== repoSwitchGeneration ||
        repoId !== targetRepoId ||
        !amend
      ) {
        return {
          ok: false,
          amend,
          stale: true,
          baseline: null,
          error: null,
        };
      }

      const normalizedRespHead = normalizeOid(response.headOid);
      if (
        response.repoId !== targetRepoId ||
        (capturedHasHeadOid &&
          capturedHeadOid !== null &&
          normalizedRespHead !== capturedHeadOid) ||
        (hasKnownHeadOid &&
          knownHeadOid !== null &&
          normalizedRespHead !== knownHeadOid)
      ) {
        amendBaselineLoading = false;
        return {
          ok: false,
          amend,
          stale: true,
          baseline: null,
          error: null,
        };
      }

      const derived = reconcileBaselineWithKnownRefs(
        deriveAmendBaselineState(response),
        targetRepoId,
      );
      amendBaselineLoading = false;

      // 同步基线中确认的 HEAD OID 与暂存版本（仅在当前尚未记录或版本前进时更新）
      if (normalizedRespHead !== null && !hasKnownHeadOid) {
        knownHeadOid = normalizedRespHead;
        hasKnownHeadOid = true;
      }
      if (knownHeadKind === null && derived.hasHead) {
        knownHeadKind = 'Normal';
      }

      if (!derived.hasHead || !derived.canAmend) {
        const unavailableReason =
          getAmendUnavailableReason({
            hasRepo: true,
            headKind: knownHeadKind,
            operationKind: knownOperationKind,
            conflictCount: knownConflictCount,
            baseline: derived,
          }) ?? '当前仓库状态不允许执行 Amend';
        const unavailableErr: AppError = {
          code: knownConflictCount > 0 ? 'RepoConflict' : 'InvalidInput',
          message: unavailableReason,
          retryable: false,
          details: {
            reason: 'amend_not_allowed',
            headOid: derived.headOid,
            canAmendMessageOnly: derived.canAmendMessageOnly,
          },
        };
        if (revertOnFailure) {
          restorePreAmendDraftAndResetFields({
            preserveBaseline: derived,
            preserveError: unavailableErr,
            preserveEditedDuringLoad: true,
          });
        } else {
          amendBaseline = derived;
          amendBaselineError = unavailableErr;
          persistCurrentSlot();
        }
        return {
          ok: false,
          amend,
          stale: false,
          baseline: derived,
          error: unavailableErr,
        };
      }

      amendBaseline = derived;
      amendBaselineError = null;

      // 仅在非漂移保稿重载时执行按字段独立回填，杜绝单字段编辑导致旧普通草稿另一字段混入 Amend（R1-P1-02）
      if (fetchOptions?.preserveUserDraft !== true) {
        const nextSubject = amendDraftModifiedFields.subject
          ? subject
          : derived.headSubject;
        const nextBody = amendDraftModifiedFields.body
          ? body
          : derived.headBody;
        const changed = subject !== nextSubject || body !== nextBody;
        subject = nextSubject;
        body = nextBody;
        amendBaselineApplied = true;
        if (changed) {
          draftRevision += 1;
        }
      }

      if (fetchOptions?.keepConfirmationRequired === true) {
        amendTargetConfirmationRequired = true;
      }

      persistCurrentSlot();
      return {
        ok: true,
        amend: true,
        stale: false,
        baseline: derived,
        error: null,
      };
    } catch (err) {
      if (
        disposed ||
        capturedReqSeq !== amendBaselineRequestSeq ||
        capturedRepoGen !== repoSwitchGeneration ||
        repoId !== targetRepoId ||
        !amend
      ) {
        return {
          ok: false,
          amend,
          stale: true,
          baseline: null,
          error: null,
        };
      }

      const normalizedErr = normalizeAndSanitizeError(err);
      amendBaselineLoading = false;

      // 识别后端返回的 Unborn HEAD 不可 Amend 错误，同步标记 knownHeadKind 以便 UI 持久禁用并展示原因
      if (
        normalizedErr.code === 'InvalidInput' &&
        /unborn/i.test(normalizedErr.message)
      ) {
        knownHeadKind = 'Unborn';
      }

      if (revertOnFailure) {
        restorePreAmendDraftAndResetFields({
          preserveBaseline: null,
          preserveError: normalizedErr,
          preserveEditedDuringLoad: true,
        });
      } else {
        amendBaselineError = normalizedErr;
        persistCurrentSlot();
      }

      return {
        ok: false,
        amend,
        stale: false,
        baseline: null,
        error: normalizedErr,
      };
    }
  }

  /**
   * 仅重新核实当前 Amend 基准的远端已推送风险与可 Amend 状态（R1-P2-05）：
   * - 不触碰用户草稿、不改变 `amendTargetConfirmationRequired`、不闪烁 `amendBaselineLoading`；
   * - 仅在 HEAD OID 仍与预期完全一致时增量更新风险字段，并在存在自定义跟踪引用映射时保留前端精确判定。
   */
  async function reverifyAmendBaselineRiskInBackground(
    loader: AmendBaselineLoader,
    targetRepoId: string,
    expectedHeadOid: string,
  ): Promise<AmendToggleResult | null> {
    const capturedRiskSeq = (amendRiskReverifySeq += 1);
    const capturedRepoGen = repoSwitchGeneration;
    lastAmendBaselineLoaders.set(targetRepoId, loader);

    try {
      const response = await loader({ repoId: targetRepoId });
      if (
        disposed ||
        capturedRiskSeq !== amendRiskReverifySeq ||
        capturedRepoGen !== repoSwitchGeneration ||
        repoId !== targetRepoId ||
        !amend ||
        amendBaseline === null
      ) {
        return {
          ok: false,
          amend,
          stale: true,
          baseline: null,
          error: null,
        };
      }

      const normalizedRespHead = normalizeOid(response.headOid);
      if (
        response.repoId !== targetRepoId ||
        normalizedRespHead !== expectedHeadOid ||
        amendBaseline.headOid !== expectedHeadOid ||
        (hasKnownHeadOid && knownHeadOid !== null && knownHeadOid !== expectedHeadOid)
      ) {
        return {
          ok: false,
          amend,
          stale: true,
          baseline: null,
          error: null,
        };
      }

      const derived = reconcileBaselineWithKnownRefs(
        deriveAmendBaselineState(response),
        targetRepoId,
      );
      amendBaseline = {
        ...amendBaseline,
        stateVersion: derived.stateVersion,
        indexVersion: derived.indexVersion,
        canAmend: derived.canAmend,
        canAmendMessageOnly: derived.canAmendMessageOnly,
        allowMessageOnlyAmend: derived.allowMessageOnlyAmend,
        isPushedToUpstream: derived.isPushedToUpstream,
        upstreamRef: derived.upstreamRef,
        warningMessage: derived.warningMessage,
      };
      persistCurrentSlot();
      return {
        ok: true,
        amend: true,
        stale: false,
        baseline: amendBaseline,
        error: null,
      };
    } catch {
      return null;
    }
  }

  /**
   * 统一处理当前仓库 HEAD 发生漂移时的 Amend 基准失效、保稿、目标确认门控与自动重载（R1-P1-01）：
   * - 立即作废一切旧 HEAD 的在途基准请求与风险核实请求；
   * - 保留用户已编辑草稿与 `preAmendDraft`，但置位 `amendTargetConfirmationRequired = true` 阻断提交与 AI 生成；
   * - 如有可用基准加载器，自动后台拉取新 HEAD 基准供用户确认（不覆写用户手改内容）。
   */
  function handleAmendHeadDrift(
    prevHeadOid: string | null,
    nextHeadOid: string | null,
  ): void {
    amendBaselineRequestSeq += 1;
    amendRiskReverifySeq += 1;
    amendBaselineLoading = false;

    if (nextHeadOid === null && knownHeadKind === 'Unborn' && amend) {
      restorePreAmendDraftAndResetFields({
        preserveBaseline: null,
        preserveError: null,
      });
      return;
    }

    if (amend) {
      if (amendDriftedFromHeadOid === null) {
        amendDriftedFromHeadOid = amendBaseline?.headOid ?? prevHeadOid;
      }
      amendBaseline = null;
      amendBaselineApplied = false;
      amendBaselineError = null;
      amendTargetConfirmationRequired = true;
      persistCurrentSlot();

      if (nextHeadOid !== null && repoId !== null && repoId.trim().length > 0) {
        const reloadLoader =
          lastAmendBaselineLoaders.get(repoId) ?? resolveAmendBaselineLoader();
        if (reloadLoader !== null) {
          void fetchAndApplyAmendBaseline(reloadLoader, repoId, false, {
            preserveUserDraft: true,
            keepConfirmationRequired: true,
          });
        }
      }
      return;
    }

    if (amendBaseline !== null && amendBaseline.headOid !== nextHeadOid) {
      amendBaseline = null;
      amendBaselineApplied = false;
    }
  }

  /**
   * 用户在 HEAD 发生漂移并重新加载新 HEAD 基准后显式确认以新 HEAD 作为 Amend 目标（R1-P1-01）：
   * - 仅当新 HEAD 基准已加载完成且与当前仓库、当前 HEAD OID 完全匹配且允许 Amend 时返回 `true`；
   * - 默认保留用户已编辑草稿，传 `applyBaselineMessage: true` 时改用新 HEAD 的原始提交说明。
   */
  function confirmAmendTarget(options?: ConfirmAmendTargetOptions): boolean {
    if (
      disposed ||
      !amend ||
      amendBaselineLoading ||
      amendBaseline === null ||
      repoId === null ||
      amendBaseline.repoId !== repoId ||
      !amendBaseline.hasHead ||
      !amendBaseline.canAmend
    ) {
      return false;
    }
    if (
      hasKnownHeadOid &&
      (knownHeadOid === null || amendBaseline.headOid !== knownHeadOid)
    ) {
      return false;
    }

    if (options?.applyBaselineMessage === true) {
      const changed =
        subject !== amendBaseline.headSubject || body !== amendBaseline.headBody;
      subject = amendBaseline.headSubject;
      body = amendBaseline.headBody;
      amendDraftModifiedFields = { subject: false, body: false };
      amendBaselineApplied = true;
      if (changed) {
        draftRevision += 1;
      }
    }

    amendTargetConfirmationRequired = false;
    amendDriftedFromHeadOid = null;
    amendBaselineError = null;
    persistCurrentSlot();
    return true;
  }

  /**
   * 切换 `--amend` 提交模式（按仓库槽独立隔离，支持可逆原稿恢复、AI 竞态中止与异步加载 AmendBaseline）：
   * - 勾选 Amend（`true`）：
   *   1) 若已知仓库不可 Amend（如 Unborn HEAD / 冲突 / 进行中操作），拒绝开启并记录明确原因；
   *   2) 立即中止在途 AI 流并作废旧预览（`reason: 'amend_toggled'`），确保 direct 模式下先还原出真实用户原稿；
   *   3) 将普通模式原稿保存到当前仓库槽的可逆备份 `preAmendDraft`；
   *   4) 在有可用 `baselineLoader` 时异步调用 `repoGetAmendBaseline({ repoId })` 并按字段独立回填 `headSubject`/`headBody` 与 `amendBaseline`。
   * - 取消勾选 Amend（`false`）：
   *   1) 递增请求序号作废一切在途 `AmendBaseline` 响应；
   *   2) 立即中止在途 AI 流并作废旧预览（`reason: 'amend_toggled'`）；
   *   3) 从 `preAmendDraft` 无损恢复勾选 Amend 前保存的普通原稿，清空 Amend 基准与漂移确认提示。
   */
  function setAmend(
    value: boolean,
    options?: SetAmendOptions,
  ): Promise<AmendToggleResult> {
    if (disposed) {
      return Promise.resolve({
        ok: false,
        amend,
        stale: false,
        baseline: amendBaseline,
        error: {
          code: 'InvalidInput',
          message: '当前草稿状态库已销毁，无法切换 Amend 模式。',
          retryable: false,
          details: null,
        },
      });
    }

    if (value) {
      // 同步前置门控：已知未开仓、Unborn HEAD、存在未解决冲突或进行中操作时直接拒绝开启并提示原因
      const preReason = getAmendUnavailableReason({
        hasRepo: repoId !== null,
        headKind: knownHeadKind,
        operationKind: knownOperationKind,
        conflictCount: knownConflictCount,
      });
      if (preReason !== null) {
        const blockedErr: AppError = {
          code: knownConflictCount > 0 ? 'RepoConflict' : 'InvalidInput',
          message: preReason,
          retryable: false,
          details: {
            reason: 'amend_unavailable',
            headKind: knownHeadKind,
            operationKind: knownOperationKind,
            conflictCount: knownConflictCount,
          },
        };
        amendBaselineError = blockedErr;
        persistCurrentSlot();
        return Promise.resolve({
          ok: false,
          amend: false,
          stale: false,
          baseline: amendBaseline,
          error: blockedErr,
        });
      }

      if (amend) {
        if (options?.forceReload === true) {
          return loadAmendBaseline(options.baselineLoader);
        }
        return Promise.resolve({
          ok: true,
          amend: true,
          stale: false,
          baseline: amendBaseline,
          error: amendBaselineError,
        });
      }

      // 先中止在途 AI 生成（direct 模式下会先恢复真实普通原稿），再捕获干净原稿备份并切换模式
      invalidateExistingPreview('amend_toggled');
      preAmendDraft = {
        subject,
        body,
      };
      amend = true;
      amendBaseline = null;
      amendBaselineError = null;
      amendBaselineApplied = false;
      amendDraftModifiedFields = { subject: false, body: false };
      amendTargetConfirmationRequired = false;
      amendDriftedFromHeadOid = null;
      persistCurrentSlot();

      const effectiveLoader = resolveAmendBaselineLoader(options?.baselineLoader);
      if (effectiveLoader === null || repoId === null || repoId.trim().length === 0) {
        return Promise.resolve({
          ok: true,
          amend: true,
          stale: false,
          baseline: amendBaseline,
          error: null,
        });
      }

      return fetchAndApplyAmendBaseline(effectiveLoader, repoId, true);
    }

    // 取消勾选 Amend：无论此前处于加载中还是已就绪，均立即作废在途基准请求与 AI 流并无损恢复原稿
    amendBaselineRequestSeq += 1;
    amendRiskReverifySeq += 1;
    if (
      !amend &&
      !amendBaselineLoading &&
      amendBaseline === null &&
      amendBaselineError === null &&
      !amendTargetConfirmationRequired
    ) {
      return Promise.resolve({
        ok: true,
        amend: false,
        stale: false,
        baseline: null,
        error: null,
      });
    }

    const wasAmend = amend;
    amend = false;
    amendBaselineLoading = false;
    if (wasAmend) {
      invalidateExistingPreview('amend_toggled');
    }
    restorePreAmendDraftAndResetFields({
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

  /** 切换 Amend 勾选状态（等价于 `setAmend(!amend, options)`） */
  function toggleAmend(options?: SetAmendOptions): Promise<AmendToggleResult> {
    return setAmend(!amend, options);
  }

  /** 在已勾选 Amend 状态下显式加载或刷新 Amend 基准信息（漂移待确认期间保留用户已编辑草稿并继续要求确认） */
  function loadAmendBaseline(
    loaderOverride?: AmendBaselineLoader,
  ): Promise<AmendToggleResult> {
    if (disposed || !amend || repoId === null || repoId.trim().length === 0) {
      return Promise.resolve({
        ok: false,
        amend,
        stale: false,
        baseline: amendBaseline,
        error: null,
      });
    }
    const effectiveLoader = resolveAmendBaselineLoader(
      loaderOverride ?? lastAmendBaselineLoaders.get(repoId),
    );
    if (effectiveLoader === null) {
      return Promise.resolve({
        ok: false,
        amend: true,
        stale: false,
        baseline: amendBaseline,
        error: null,
      });
    }
    return fetchAndApplyAmendBaseline(effectiveLoader, repoId, false, {
      preserveUserDraft: amendTargetConfirmationRequired,
      keepConfirmationRequired: amendTargetConfirmationRequired,
    });
  }

  /**
   * 同步仓库引用树快照（R1-P2-05）：
   * - 若检测到 HEAD OID 漂移，立即走 `onHeadOidChanged` 触发 Amend 目标漂移保护；
   * - 若 HEAD OID 未变但远端引用、跟踪引用或领先/落后状态变化，即时依据 `refs`（含自定义跟踪引用映射）重新核实 `isPushedToUpstream` / `upstreamRef` / `warningMessage`，并在有可用加载器时后台重验。
   */
  function syncRepoRefs(
    refs: RefTreeSnapshot | null,
    options?: SyncRepoRefsOptions,
  ): Promise<AmendToggleResult | null> {
    if (disposed || refs === null || repoId === null || refs.repoId !== repoId) {
      return Promise.resolve(null);
    }

    const nextRefsHead = normalizeOid(refs.headOid);
    if (hasKnownHeadOid && nextRefsHead !== knownHeadOid) {
      latestRepoRefs = refs;
      lastSyncedRefsFingerprint = computeRepoRefsFingerprint(refs);
      onHeadOidChanged(nextRefsHead);
      return Promise.resolve(null);
    }

    const nextFingerprint = computeRepoRefsFingerprint(refs);
    const refsChanged = nextFingerprint !== lastSyncedRefsFingerprint;
    latestRepoRefs = refs;
    lastSyncedRefsFingerprint = nextFingerprint;

    if (!refsChanged && options?.forceReverify !== true) {
      persistCurrentSlot();
      return Promise.resolve(null);
    }

    if (!amend || amendBaseline === null || amendBaseline.repoId !== repoId) {
      persistCurrentSlot();
      return Promise.resolve(null);
    }

    const riskEval = evaluateAmendPushedRiskFromRefs(refs, amendBaseline.headOid);
    if (riskEval.determined) {
      amendBaseline = applyPushedRiskToAmendBaseline(
        amendBaseline,
        riskEval.isPushedToUpstream,
        riskEval.upstreamRef,
      );
      persistCurrentSlot();
      // 自定义跟踪引用映射（非 refs/remotes/）由前端 refs 权威判定，避免被仅认 refs/remotes/ 的后端覆盖回 false
      if (riskEval.usedCustomTrackingRef) {
        return Promise.resolve({
          ok: true,
          amend: true,
          stale: false,
          baseline: amendBaseline,
          error: null,
        });
      }
    } else {
      persistCurrentSlot();
    }

    const effectiveLoader = resolveAmendBaselineLoader(
      options?.baselineLoader ?? lastAmendBaselineLoaders.get(repoId),
    );
    if (effectiveLoader === null) {
      return Promise.resolve({
        ok: true,
        amend: true,
        stale: false,
        baseline: amendBaseline,
        error: null,
      });
    }

    return reverifyAmendBaselineRiskInBackground(
      effectiveLoader,
      repoId,
      amendBaseline.headOid,
    );
  }

  /** 显式重新核实当前 Amend 基准的远端已推送风险（HEAD OID 不变但外部发生 Push/Fetch/Upstream 变化时调用，R1-P2-05） */
  function reverifyAmendPushedRisk(
    options?: SyncRepoRefsOptions,
  ): Promise<AmendToggleResult | null> {
    if (
      disposed ||
      !amend ||
      amendBaseline === null ||
      repoId === null ||
      amendBaseline.repoId !== repoId
    ) {
      return Promise.resolve(null);
    }
    const effectiveLoader = resolveAmendBaselineLoader(
      options?.baselineLoader ?? lastAmendBaselineLoaders.get(repoId),
    );
    if (effectiveLoader === null) {
      return Promise.resolve({
        ok: true,
        amend: true,
        stale: false,
        baseline: amendBaseline,
        error: null,
      });
    }
    return reverifyAmendBaselineRiskInBackground(
      effectiveLoader,
      repoId,
      amendBaseline.headOid,
    );
  }

  /** 同步仓库快照的 HEAD 类型、进行中操作与冲突数（不触发切仓，供 Composer 与 syncRepoSnapshot 共用） */
  function syncRepoMetadata(snapshot: RepoSnapshot | null): void {
    if (snapshot === null || repoId !== snapshot.repoId) {
      return;
    }
    const prevHeadKind = knownHeadKind;
    const prevOpKind = knownOperationKind;
    const prevConflicts = knownConflictCount;

    knownHeadKind = snapshot.headKind;
    knownOperationKind = snapshot.operationKind;
    knownConflictCount = snapshot.conflictCount;

    // 若仓库变为 Unborn HEAD（无历史提交可修正），立即安全退出 Amend 并恢复原稿
    if (snapshot.headKind === 'Unborn' && amend) {
      amendBaselineRequestSeq += 1;
      invalidateExistingPreview('head_changed');
      restorePreAmendDraftAndResetFields({
        preserveBaseline: null,
        preserveError: null,
      });
      return;
    }

    // 若之前因 Unborn、冲突或进行中操作留下了不可 Amend 基准/错误，在阻断条件全部解除后自动清理以便重新勾选
    const isNowCleanForAmend =
      knownHeadKind !== 'Unborn' &&
      knownOperationKind === 'None' &&
      knownConflictCount === 0;
    const metadataChanged =
      prevHeadKind !== knownHeadKind ||
      prevOpKind !== knownOperationKind ||
      prevConflicts !== knownConflictCount;

    if (metadataChanged && !amend && isNowCleanForAmend) {
      if (amendBaseline !== null && !amendBaseline.canAmend) {
        amendBaseline = null;
      }
      if (amendBaselineError !== null) {
        amendBaselineError = null;
      }
    }

    if (metadataChanged) {
      persistCurrentSlot();
    }
  }

  /** 更新当前 Store 所属窗口标识；窗口归属变化时立即中止或作废在途 AI 请求（P1-16） */
  function setWindowId(nextWindowId: string): void {
    const trimmed = nextWindowId.trim();
    if (trimmed.length === 0 || trimmed === windowId) {
      return;
    }
    if (streamPhase === 'streaming') {
      terminateActiveStream('repo_switch');
    } else if (activeStream !== null || streamPhase !== 'idle') {
      invalidateExistingPreview('repo_switch');
    }
    windowId = trimmed;
  }

  /** 开启新的 AI 流式预览会话（不清空用户原草稿；递增本地会话代际并拒绝复用历史 requestId） */
  function beginAiStream(
    identity: AiStreamIdentity,
    onCancel?: AiStreamCancelCallback,
  ): boolean {
    if (
      disposed ||
      identity.requestId.trim().length === 0 ||
      identity.operationId.trim().length === 0 ||
      identity.repoId.trim().length === 0 ||
      !isFiniteNumber(identity.indexVersion) ||
      !isFiniteNumber(identity.draftRevision)
    ) {
      return false;
    }

    // 防止已注销/已取消的 requestId 被复用导致旧流迟到帧污染新会话
    if (seenRequestIds.has(identity.requestId)) {
      return false;
    }

    if (repoId !== null && repoId !== identity.repoId) {
      return false;
    }
    if (
      identity.windowId !== undefined &&
      identity.windowId.trim().length > 0 &&
      identity.windowId.trim() !== windowId
    ) {
      return false;
    }
    if (knownIndexVersion !== null && identity.indexVersion < knownIndexVersion) {
      return false;
    }
    if (identity.draftRevision !== draftRevision) {
      return false;
    }
    const currentMode: AiCommitMode = amend ? 'amend' : 'normal';
    if (identity.commitMode !== undefined && identity.commitMode !== currentMode) {
      return false;
    }

    const normalizedIdentityBaseOid =
      identity.baseOid !== undefined ? normalizeOid(identity.baseOid) : undefined;
    if (
      normalizedIdentityBaseOid !== undefined &&
      !isBaseOidMatchingCurrentContext(normalizedIdentityBaseOid)
    ) {
      return false;
    }

    if (streamPhase === 'streaming') {
      terminateActiveStream('superseded');
    }

    if (repoId === null) {
      repoId = identity.repoId;
    }
    knownIndexVersion = identity.indexVersion;
    persistCurrentSlot();

    streamSessionGeneration += 1;
    activeStreamSessionGen = streamSessionGeneration;
    addBoundedSetEntry(
      seenRequestIds,
      identity.requestId,
      maxSeenRequestIds,
      identity.requestId,
    );

    // 精确保持 10D.2 identity 字段形状，仅当调用方传入可选字段时附带
    const boundIdentity: AiStreamIdentity = {
      requestId: identity.requestId,
      operationId: identity.operationId,
      repoId: identity.repoId,
      indexVersion: identity.indexVersion,
      draftRevision: identity.draftRevision,
      ...(identity.commitMode !== undefined ? { commitMode: identity.commitMode } : {}),
      ...(identity.baseOid !== undefined ? { baseOid: identity.baseOid } : {}),
      ...(identity.windowId !== undefined ? { windowId: identity.windowId } : {}),
    };

    const resolvedHasBaseOid =
      normalizedIdentityBaseOid !== undefined ||
      hasKnownHeadOid ||
      (amend && amendBaseline !== null && amendBaseline.hasHead);
    const resolvedBaseOid =
      normalizedIdentityBaseOid !== undefined
        ? normalizedIdentityBaseOid
        : resolveAiBaseOid();

    activeStream = boundIdentity;
    activeStreamAmend = amend;
    activeStreamCommitMode = identity.commitMode ?? currentMode;
    activeStreamBaseOid = resolvedBaseOid;
    activeStreamHasBaseOid = resolvedHasBaseOid;
    activeStreamHeadOid = hasKnownHeadOid ? knownHeadOid : null;
    activeStreamHasHeadOid = hasKnownHeadOid;
    activeStreamWindowId =
      identity.windowId && identity.windowId.trim().length > 0
        ? identity.windowId.trim()
        : windowId;
    activeRequest = {
      repoId: identity.repoId,
      requestId: identity.requestId,
      operationId: identity.operationId,
      indexVersion: identity.indexVersion,
      commitMode: activeStreamCommitMode,
      baseOid: identity.baseOid ?? null,
      draftRevision: identity.draftRevision,
    };
    preGenerationDraft = {
      subject,
      body,
      draftRevision,
    };
    manuallyEditedFields = { subject: false, body: false };
    directAppliedFields = { subject: false, body: false };
    activeApplyMode = 'preview';
    streamPhase = 'streaming';
    streamBuffer = '';
    previewSubject = '';
    previewBody = '';
    lastSeq = 0;
    terminalSeen = false;
    discardPreview = false;
    activeSession = null;
    setRequestDispatchState(identity.requestId, 'uninvoked');
    streamError = null;
    streamProgressMessage = null;
    cancelledByManualEdit = false;
    previewInvalidated = false;
    previewInvalidReason = null;
    onCancelStream = onCancel ?? null;
    onCancelErrorStream = defaultOnCancelError;
    return true;
  }

  /** 为当前活跃流式会话绑定永久附带本地会话代际的帧接收闭包；会话中止或切换后该闭包永久失效 */
  function createSessionFrameHandler(): (
    frame: IpcStreamFrame,
    context?: Omit<AiStreamFrameContext, 'sessionGeneration'>,
  ) => boolean {
    const boundGeneration = activeStreamSessionGen;
    return (frame, context) => {
      if (boundGeneration <= 0) {
        return false;
      }
      return applyStreamFrame(frame, {
        ...context,
        sessionGeneration: boundGeneration,
      });
    };
  }

  /** 喂入单帧后端 `IpcStreamFrame`；严格校验本地会话代际、双 ID、仓库/暂存/草稿/模式上下文、严格递增 seq 与唯一终态 */
  function applyStreamFrame(
    frame: IpcStreamFrame,
    context?: AiStreamFrameContext,
  ): boolean {
    // 10I P0-09：若该帧归属处于 in_flight 且已开启 discardPreview 的取消竞态请求，丢弃增量并仅收口真实终态帧
    if (isIpcStreamFrame(frame)) {
      const candidateReqId =
        frame.kind === 'progress' ? (frame.requestId ?? null) : frame.requestId;
      if (candidateReqId !== null) {
        const discardedSession = trackedSessions.get(candidateReqId);
        if (
          discardedSession !== undefined &&
          discardedSession.discardPreview &&
          discardedSession.dispatchState === 'in_flight'
        ) {
          return handleDiscardedInFlightFrame(discardedSession, frame);
        }
      }
    }

    if (
      activeStream === null ||
      streamPhase !== 'streaming' ||
      terminalSeen ||
      activeStreamSessionGen <= 0 ||
      requestTerminals.has(activeStream.requestId)
    ) {
      return false;
    }

    if (
      context?.sessionGeneration !== undefined &&
      context.sessionGeneration !== activeStreamSessionGen
    ) {
      return false;
    }

    if (!isIpcStreamFrame(frame)) {
      return false;
    }

    const frameRequestId =
      frame.kind === 'progress' ? (frame.requestId ?? null) : frame.requestId;
    if (
      frameRequestId !== activeStream.requestId ||
      frame.operationId !== activeStream.operationId
    ) {
      return false;
    }

    if (repoId !== null && activeStream.repoId !== repoId) {
      return false;
    }
    if (activeStreamWindowId !== windowId) {
      return false;
    }
    if (
      context?.currentRepoId !== undefined &&
      context.currentRepoId !== activeStream.repoId
    ) {
      return false;
    }
    if (
      context?.currentWindowId !== undefined &&
      context.currentWindowId.trim() !== activeStreamWindowId
    ) {
      return false;
    }
    if (knownIndexVersion !== null && activeStream.indexVersion !== knownIndexVersion) {
      return false;
    }
    if (
      context?.currentIndexVersion !== undefined &&
      context.currentIndexVersion !== activeStream.indexVersion
    ) {
      return false;
    }
    if (
      activeStreamHasHeadOid &&
      hasKnownHeadOid &&
      activeStreamHeadOid !== knownHeadOid
    ) {
      return false;
    }
    if (
      activeStreamHasBaseOid &&
      !isBaseOidMatchingCurrentContext(activeStreamBaseOid)
    ) {
      return false;
    }
    if (context?.currentHeadOid !== undefined && activeStreamHasHeadOid) {
      if (normalizeOid(context.currentHeadOid) !== activeStreamHeadOid) {
        return false;
      }
    }
    if (context?.currentBaseOid !== undefined && activeStreamHasBaseOid) {
      if (normalizeOid(context.currentBaseOid) !== activeStreamBaseOid) {
        return false;
      }
    }
    if (activeStream.draftRevision !== draftRevision) {
      return false;
    }
    if (
      context?.currentDraftRevision !== undefined &&
      context.currentDraftRevision !== activeStream.draftRevision
    ) {
      return false;
    }
    if (activeStreamAmend !== amend) {
      return false;
    }
    if (
      context?.currentCommitMode !== undefined &&
      context.currentCommitMode !== activeStreamCommitMode
    ) {
      return false;
    }

    if (frame.seq <= lastSeq) {
      return false;
    }

    lastSeq = frame.seq;
    if (activeSession !== null && activeSession.identity.requestId === activeStream.requestId) {
      activeSession.lastSeq = frame.seq;
    }

    switch (frame.kind) {
      case 'progress':
        streamProgressMessage = sanitizeAiErrorMessage(frame.message ?? frame.phase);
        return true;

      case 'delta': {
        streamBuffer += frame.chunk;
        const parsed = parseCommitMessagePreview(streamBuffer);
        previewSubject = parsed.subject;
        previewBody = parsed.body;
        if (activeApplyMode === 'direct') {
          let changed = false;
          // P0-07：分离生成缓冲与用户原稿，仅在对应字段有非空生成内容且未被手改时更新展示，绝不用空正文清空原稿
          if (!manuallyEditedFields.subject && parsed.subject.length > 0) {
            if (subject !== parsed.subject) {
              subject = parsed.subject;
              changed = true;
            }
            if (!directAppliedFields.subject) {
              directAppliedFields = { ...directAppliedFields, subject: true };
            }
          }
          if (!manuallyEditedFields.body && parsed.body.length > 0) {
            if (body !== parsed.body) {
              body = parsed.body;
              changed = true;
            }
            if (!directAppliedFields.body) {
              directAppliedFields = { ...directAppliedFields, body: true };
            }
          }
          if (changed) {
            persistCurrentSlot();
          }
        }
        return true;
      }

      case 'completed': {
        const finalizedIdentity = activeStream;
        const finalizeCb = activeFinalizeCallback;
        const channelToDispose = activeChannel;
        terminalSeen = true;
        streamPhase = 'completed';
        streamProgressMessage = null;
        activeStreamSessionGen = 0;
        onCancelStream = null;
        onCancelErrorStream = null;
        activeFinalizeCallback = null;
        activeChannel = null;
        activeTransport = null;
        activeTransportRequestId = null;
        activeTransportInFlight = false;
        preGenerationDraft = null;
        directAppliedFields = { subject: false, body: false };
        if (activeApplyMode === 'direct') {
          persistCurrentSlot();
        }
        releaseTrackedSession(finalizedIdentity.requestId, true);
        if (channelToDispose !== null && !channelToDispose.isDisposed) {
          channelToDispose.dispose();
        }
        recordRequestTerminal(finalizedIdentity, 'completed', null, null);
        finalizeCb?.('completed', null, null);
        return true;
      }

      case 'failed': {
        const finalizedIdentity = activeStream;
        const finalizeCb = activeFinalizeCallback;
        const channelToDispose = activeChannel;
        const normalizedErr = normalizeAndSanitizeError(frame.error);
        restorePreGenerationDraftFields();
        terminalSeen = true;
        streamPhase = 'failed';
        streamError = normalizedErr;
        streamProgressMessage = null;
        previewInvalidated = true;
        previewInvalidReason = null;
        activeStreamSessionGen = 0;
        onCancelStream = null;
        onCancelErrorStream = null;
        activeFinalizeCallback = null;
        activeChannel = null;
        activeTransport = null;
        activeTransportRequestId = null;
        activeTransportInFlight = false;
        releaseTrackedSession(finalizedIdentity.requestId, true);
        if (channelToDispose !== null && !channelToDispose.isDisposed) {
          channelToDispose.dispose();
        }
        recordRequestTerminal(finalizedIdentity, 'failed', null, normalizedErr);
        finalizeCb?.('failed', null, normalizedErr);
        return true;
      }

      case 'cancelled': {
        const finalizedIdentity = activeStream;
        const finalizeCb = activeFinalizeCallback;
        const channelToDispose = activeChannel;
        const finalizedWindowId = activeStreamWindowId;
        restorePreGenerationDraftFields();
        terminalSeen = true;
        streamPhase = 'cancelled';
        streamProgressMessage = null;
        previewInvalidated = true;
        previewInvalidReason = 'user_cancel';
        activeStreamSessionGen = 0;
        onCancelStream = null;
        onCancelErrorStream = null;
        activeFinalizeCallback = null;
        activeChannel = null;
        activeTransport = null;
        activeTransportRequestId = null;
        activeTransportInFlight = false;
        releaseTrackedSession(finalizedIdentity.requestId, true);
        if (channelToDispose !== null && !channelToDispose.isDisposed) {
          channelToDispose.dispose();
        }
        addBoundedSetEntry(
          succeededCancelRequestIds,
          finalizedIdentity.requestId,
          maxRequestHistory,
          null,
        );
        failedCancelTransports.delete(finalizedIdentity.requestId);
        recordRequestTerminal(finalizedIdentity, 'cancelled', 'user_cancel', null, lastSeq, true);
        updateCancelLifecycle(
          {
            requestId: finalizedIdentity.requestId,
            operationId: finalizedIdentity.operationId,
            repoId: finalizedIdentity.repoId,
            windowId: finalizedWindowId,
            phase: 'cancelled',
            reason: 'user_cancel',
            localDiscarded: true,
            backendConfirmed: true,
            cancelledBeforeInvoke: false,
            dispatchState: 'terminal',
            attempts: cancelStatuses.get(finalizedIdentity.requestId)?.attempts ?? 0,
            error: null,
          },
          true,
        );
        refreshRemainingCancelError(finalizedIdentity.requestId);
        notifyAiLifecycleListeners();
        finalizeCb?.('cancelled', 'user_cancel', null);
        return true;
      }
    }
  }

  /** 处理底层传输层 invoke / createChannel 失败：统一脱敏入库、仅当尚未进入终态时落盘唯一终态并恢复原稿 */
  function handleTransportFailure(
    boundGeneration: number,
    expectedIdentity: AiStreamIdentity,
    err: unknown,
  ): void {
    const tracked = trackedSessions.get(expectedIdentity.requestId) ?? null;
    if (
      tracked !== null &&
      tracked.discardPreview &&
      tracked.dispatchState === 'in_flight' &&
      !requestTerminals.has(expectedIdentity.requestId)
    ) {
      const normalizedErr = normalizeAndSanitizeError(err);
      if (normalizedErr.code === 'Cancelled') {
        settleDiscardedInFlightSession(
          tracked,
          'cancelled',
          tracked.cancelReason ?? 'user_cancel',
          null,
        );
      } else {
        settleDiscardedInFlightSession(tracked, 'failed', null, normalizedErr);
      }
      return;
    }

    if (
      activeStreamSessionGen !== boundGeneration ||
      activeStream === null ||
      activeStream.requestId !== expectedIdentity.requestId ||
      streamPhase !== 'streaming' ||
      terminalSeen ||
      requestTerminals.has(expectedIdentity.requestId)
    ) {
      return;
    }

    const normalizedErr = normalizeAndSanitizeError(err);
    const finalizeCb = activeFinalizeCallback;
    const channelToDispose = activeChannel;

    restorePreGenerationDraftFields();
    terminalSeen = true;
    streamProgressMessage = null;
    previewInvalidated = true;
    activeStreamSessionGen = 0;
    onCancelStream = null;
    onCancelErrorStream = null;
    activeFinalizeCallback = null;
    activeChannel = null;
    activeTransport = null;
    activeTransportRequestId = null;
    activeTransportInFlight = false;
    releaseTrackedSession(expectedIdentity.requestId, true);

    if (channelToDispose !== null && !channelToDispose.isDisposed) {
      channelToDispose.dispose();
    }

    if (normalizedErr.code === 'Cancelled') {
      streamPhase = 'cancelled';
      previewInvalidReason = 'user_cancel';
      addBoundedSetEntry(
        succeededCancelRequestIds,
        expectedIdentity.requestId,
        maxRequestHistory,
        null,
      );
      failedCancelTransports.delete(expectedIdentity.requestId);
      recordRequestTerminal(expectedIdentity, 'cancelled', 'user_cancel', null, lastSeq, true);
      updateCancelLifecycle(
        {
          requestId: expectedIdentity.requestId,
          operationId: expectedIdentity.operationId,
          repoId: expectedIdentity.repoId,
          windowId: expectedIdentity.windowId ?? activeStreamWindowId,
          phase: 'cancelled',
          reason: 'user_cancel',
          localDiscarded: true,
          backendConfirmed: true,
          cancelledBeforeInvoke: false,
          dispatchState: 'terminal',
          attempts: cancelStatuses.get(expectedIdentity.requestId)?.attempts ?? 0,
          error: null,
        },
        true,
      );
      refreshRemainingCancelError(expectedIdentity.requestId);
      notifyAiLifecycleListeners();
      finalizeCb?.('cancelled', 'user_cancel', null);
    } else {
      streamPhase = 'failed';
      streamError = normalizedErr;
      previewInvalidReason = null;
      recordRequestTerminal(expectedIdentity, 'failed', null, normalizedErr);
      finalizeCb?.('failed', null, normalizedErr);
    }
  }

  /** 处理 P1-15：底层 invoke 已正常结束但流式通道未收到任何终态事件时的明确收口，彻底避免会话永久悬空在 streaming */
  function handleMissingTerminal(
    boundGeneration: number,
    expectedIdentity: AiStreamIdentity,
  ): void {
    const missingTerminalErr: AppError = {
      code: 'Internal',
      message: 'AI 生成流已结束但未收到终态事件，已自动中止并保留原提交草稿。',
      retryable: true,
      details: {
        reason: 'missing_terminal_frame',
        requestId: expectedIdentity.requestId,
        operationId: expectedIdentity.operationId,
      },
    };

    const tracked = trackedSessions.get(expectedIdentity.requestId) ?? null;
    clearSessionTerminalGraceTimer(tracked);
    if (isPendingOrFailedBackendCancel(expectedIdentity.requestId)) {
      // R2-NEW-P1-02 / 10E-P0-05：后端取消正在进行或已失败（cancel_failed）时，
      // 绝不覆写 cancel_failed 记录、不清除 lastCancelError，也不提前关闭等待真实终态帧的 Channel。
      return;
    }
    if (
      tracked !== null &&
      tracked.discardPreview &&
      tracked.dispatchState === 'in_flight' &&
      !requestTerminals.has(expectedIdentity.requestId)
    ) {
      settleDiscardedInFlightSession(tracked, 'failed', null, missingTerminalErr);
      return;
    }

    if (
      activeStreamSessionGen !== boundGeneration ||
      activeStream === null ||
      activeStream.requestId !== expectedIdentity.requestId ||
      streamPhase !== 'streaming' ||
      terminalSeen ||
      requestTerminals.has(expectedIdentity.requestId)
    ) {
      if (
        tracked !== null &&
        tracked.dispatchState === 'in_flight' &&
        !tracked.discardPreview &&
        !isPendingOrFailedBackendCancel(expectedIdentity.requestId) &&
        !requestTerminals.has(expectedIdentity.requestId)
      ) {
        releaseTrackedSession(expectedIdentity.requestId, true);
      }
      return;
    }

    const finalizeCb = activeFinalizeCallback;
    const channelToDispose = activeChannel;

    restorePreGenerationDraftFields();
    terminalSeen = true;
    streamPhase = 'failed';
    streamError = missingTerminalErr;
    streamProgressMessage = null;
    previewInvalidated = true;
    previewInvalidReason = null;
    activeStreamSessionGen = 0;
    onCancelStream = null;
    onCancelErrorStream = null;
    activeFinalizeCallback = null;
    activeChannel = null;
    activeTransport = null;
    activeTransportRequestId = null;
    activeTransportInFlight = false;
    releaseTrackedSession(expectedIdentity.requestId, true);

    if (channelToDispose !== null && !channelToDispose.isDisposed) {
      channelToDispose.dispose();
    }

    recordRequestTerminal(expectedIdentity, 'failed', null, missingTerminalErr);
    finalizeCb?.('failed', null, missingTerminalErr);
  }

  /**
   * 通过可注入传输层（默认冻结 IPC `ai_generate_commit_message` / `ai_cancel_generation`）发起完整 AI 流式生成：
   * - 绑定全局唯一 requestId/operationId、repoId、windowId、indexVersion、HEAD/baseOid 与 draftRevision；
   * - 在实际 invoke 前再次复核全部会话/代数/归属/终态条件，杜绝微任务窗口下的 cancel -> generate 乱序；
   * - 生成期间不阻塞暂存/取消暂存等工作区操作；
   * - invoke 结束但未收到终态事件时提供明确收口，绝不永久停留在 streaming。
   */
  function startAiGeneration(
    params: StartAiGenerationParams,
    options?: StartAiGenerationOptions,
  ): AiGenerationHandle {
    const makeRejected = (skipReason: AiGenerationSkipReason): AiGenerationHandle => ({
      started: false,
      skipReason,
      request: null,
      identity: null,
      done: Promise.resolve({
        requestId: null,
        operationId: null,
        terminal: 'rejected',
        reason: null,
        error: null,
        subject,
        body,
      }),
    });

    if (disposed) {
      return makeRejected('disposed');
    }

    const targetRepoId = params.repoId ?? repoId;
    if (
      targetRepoId === null ||
      targetRepoId.trim().length === 0 ||
      !isFiniteNumber(params.indexVersion)
    ) {
      return makeRejected('invalid_params');
    }

    if (repoId !== null && repoId !== targetRepoId) {
      return makeRejected('repo_mismatch');
    }
    const targetWindowId =
      params.windowId && params.windowId.trim().length > 0
        ? params.windowId.trim()
        : windowId;
    if (targetWindowId !== windowId) {
      return makeRejected('window_mismatch');
    }
    if (knownIndexVersion !== null && params.indexVersion < knownIndexVersion) {
      return makeRejected('stale_index_version');
    }
    if (
      params.baseOid !== undefined &&
      !isBaseOidMatchingCurrentContext(normalizeOid(params.baseOid))
    ) {
      return makeRejected('stale_base_oid');
    }

    const expectedMode: AiCommitMode = amend ? 'amend' : 'normal';
    if (params.commitMode !== undefined && params.commitMode !== expectedMode) {
      return makeRejected('commit_mode_mismatch');
    }
    if (amend && !evaluateAmendAiReadiness().allowed) {
      return makeRejected('amend_baseline_not_ready');
    }

    // P0-07：解析并校验 AI 配置绑定字段（优先显式 params，缺省自动读取 store 已确认绑定）
    const resolvedConfigVersion =
      params.configVersion !== undefined
        ? params.configVersion
        : confirmedAiConfigBinding?.configVersion;
    const resolvedExpectedBaseUrl =
      params.expectedBaseUrl !== undefined
        ? params.expectedBaseUrl.trim()
        : confirmedAiConfigBinding?.expectedBaseUrl;
    const resolvedExpectedModel =
      params.expectedModel !== undefined
        ? params.expectedModel.trim()
        : confirmedAiConfigBinding?.expectedModel;

    if (
      resolvedConfigVersion !== undefined &&
      (typeof resolvedConfigVersion !== 'number' ||
        !Number.isSafeInteger(resolvedConfigVersion) ||
        resolvedConfigVersion < 1)
    ) {
      return makeRejected('invalid_params');
    }
    if (
      resolvedExpectedBaseUrl !== undefined &&
      resolvedExpectedBaseUrl.length === 0
    ) {
      return makeRejected('invalid_params');
    }
    if (
      resolvedExpectedModel !== undefined &&
      resolvedExpectedModel.length === 0
    ) {
      return makeRejected('invalid_params');
    }

    // 已有进行中请求：若非显式重新生成（replaceActive），阻止重复触发
    if (streamPhase === 'streaming' && !terminalSeen) {
      if (options?.replaceActive !== true) {
        return makeRejected('already_streaming');
      }
      terminateActiveStream('superseded');
    }

    const resolvedBaseOidParam =
      params.baseOid !== undefined
        ? params.baseOid
        : hasKnownHeadOid || (amend && amendBaseline !== null && amendBaseline.hasHead)
          ? resolveAiBaseOid()
          : undefined;

    const baseIdentity = issueAiStreamIdentity({
      repoId: targetRepoId,
      indexVersion: params.indexVersion,
      draftRevision,
      commitMode: expectedMode,
      ...(resolvedBaseOidParam !== undefined ? { baseOid: resolvedBaseOidParam } : {}),
      ...(params.windowId !== undefined ? { windowId: targetWindowId } : {}),
    });
    if (baseIdentity === null) {
      return makeRejected('invalid_params');
    }

    const identity: AiStreamIdentity = {
      ...baseIdentity,
      requestId:
        params.requestId && params.requestId.trim().length > 0
          ? params.requestId.trim()
          : baseIdentity.requestId,
      operationId:
        params.operationId && params.operationId.trim().length > 0
          ? params.operationId.trim()
          : baseIdentity.operationId,
    };

    if (seenRequestIds.has(identity.requestId)) {
      return makeRejected('duplicate_request_id');
    }

    if (!beginAiStream(identity, options?.onCancel)) {
      return makeRejected('invalid_params');
    }

    const effectiveTransport = options?.transport ?? defaultAiTransport;
    const effectiveTerminalGraceMs = resolveTerminalFrameGraceMs(
      options?.terminalFrameGraceMs,
      defaultTerminalFrameGraceMs,
    );
    const request: AiGenerateCommitRequest = {
      repoId: identity.repoId,
      requestId: identity.requestId,
      operationId: identity.operationId,
      indexVersion: identity.indexVersion,
      commitMode: expectedMode,
      baseOid: params.baseOid !== undefined ? params.baseOid : resolveAiBaseOid(),
      draftRevision: identity.draftRevision,
      ...(resolvedConfigVersion !== undefined
        ? { configVersion: resolvedConfigVersion }
        : {}),
      ...(resolvedExpectedBaseUrl !== undefined
        ? { expectedBaseUrl: resolvedExpectedBaseUrl }
        : {}),
      ...(resolvedExpectedModel !== undefined
        ? { expectedModel: resolvedExpectedModel }
        : {}),
    };

    activeApplyMode = params.applyMode ?? 'preview';
    activeRequest = request;
    activeStreamCommitMode = expectedMode;
    if (params.baseOid !== undefined) {
      activeStreamBaseOid = normalizeOid(params.baseOid);
      activeStreamHasBaseOid = true;
    }
    activeStreamWindowId = targetWindowId;
    activeTransport = effectiveTransport;
    activeTransportRequestId = request.requestId;
    activeTransportInFlight = false;
    onCancelErrorStream = options?.onCancelError ?? defaultOnCancelError;

    const boundGeneration = activeStreamSessionGen;
    const boundRepoGeneration = repoSwitchGeneration;
    const boundWindowId = targetWindowId;
    const sessionFrameHandler = createSessionFrameHandler();

    let sessionFinalized = false;
    let resolveDone!: (outcome: AiGenerationOutcome) => void;
    const done = new Promise<AiGenerationOutcome>((resolve) => {
      resolveDone = resolve;
    });

    const finalizeSession = (
      terminal: AiStreamTerminalKind,
      reason: AiStreamCancelReason | null,
      error: AppError | null,
    ): void => {
      if (sessionFinalized) {
        return;
      }
      sessionFinalized = true;
      resolveDone({
        requestId: identity.requestId,
        operationId: identity.operationId,
        terminal,
        reason,
        error,
        subject: previewSubject,
        body: previewBody,
      });
    };

    activeFinalizeCallback = finalizeSession;

    // 10I P0-09：创建独立按请求追踪的传输会话，初始状态严格为 uninvoked
    const session: TrackedAiRequestSession = {
      identity,
      windowId: targetWindowId,
      transport: effectiveTransport,
      onCancelError: onCancelErrorStream,
      dispatchState: 'uninvoked',
      discardPreview: false,
      cancelReason: null,
      channel: null,
      terminalGraceTimer: null,
      lastSeq: 0,
      finalizeDone: finalizeSession,
    };
    trackedSessions.set(identity.requestId, session);
    activeSession = session;
    setRequestDispatchState(identity.requestId, 'uninvoked');

    const createChannelFn =
      effectiveTransport.createChannel ??
      ((onMsg, binding) => createIpcChannel<IpcStreamFrame>(onMsg, binding));

    const canDispatchToTransport = (channel: IpcChannelLike<IpcStreamFrame>): boolean => {
      if (
        disposed ||
        sessionFinalized ||
        session.dispatchState !== 'uninvoked' ||
        session.discardPreview ||
        activeStreamSessionGen !== boundGeneration ||
        activeStream === null ||
        activeStream.requestId !== identity.requestId ||
        activeStream.operationId !== identity.operationId ||
        streamPhase !== 'streaming' ||
        terminalSeen ||
        requestTerminals.has(identity.requestId) ||
        repoId !== identity.repoId ||
        repoSwitchGeneration !== boundRepoGeneration ||
        windowId !== boundWindowId ||
        (knownIndexVersion !== null && knownIndexVersion !== identity.indexVersion) ||
        (activeStreamHasHeadOid &&
          hasKnownHeadOid &&
          activeStreamHeadOid !== knownHeadOid) ||
        (activeStreamHasBaseOid &&
          !isBaseOidMatchingCurrentContext(activeStreamBaseOid)) ||
        draftRevision !== identity.draftRevision ||
        activeStreamAmend !== amend ||
        channel.isCancelled ||
        channel.isDisposed
      ) {
        return false;
      }
      return true;
    };

    const startTransportWithChannel = (channel: IpcChannelLike<IpcStreamFrame>): void => {
      if (!canDispatchToTransport(channel)) {
        if (!channel.isCancelled) {
          channel.cancel();
        }
        return;
      }

      session.channel = channel;
      activeChannel = channel;

      let dispatchedToBackend = false;

      void Promise.resolve()
        .then(() => {
          // P0-05 / P0-09：实际 invoke 前再次校验会话、uninvoked 态、代数、仓库/窗口归属、HEAD/Index 与终态，彻底杜绝 cancel -> generate 乱序
          if (!canDispatchToTransport(channel)) {
            if (!channel.isCancelled) {
              channel.cancel();
            }
            return;
          }
          dispatchedToBackend = true;
          session.dispatchState = 'in_flight';
          setRequestDispatchState(identity.requestId, 'in_flight');
          if (activeSession === session) {
            activeTransportInFlight = true;
          }
          return effectiveTransport.generateCommitMessage(request, channel);
        })
        .then(() => {
          // P1-15 / P0-09 / R2-NEW-P1-02：底层 invoke 已 resolve 但大帧或终态 Channel 帧可能仍在跨边界传递；
          // 启用可取消的定时宽限窗口（setTimeout），期间保持 Channel 开放，终态帧一到达立即正常结单并 clearTimeout；
          // 仅在超过宽限仍未收到终态帧时才判定 missing_terminal_frame 并清理 Channel。
          if (
            !dispatchedToBackend ||
            disposed ||
            sessionFinalized ||
            session.dispatchState === 'terminal' ||
            session.discardPreview ||
            isPendingOrFailedBackendCancel(identity.requestId) ||
            requestTerminals.has(identity.requestId)
          ) {
            clearSessionTerminalGraceTimer(session);
            return;
          }
          clearSessionTerminalGraceTimer(session);
          session.terminalGraceTimer = setTimeout(() => {
            session.terminalGraceTimer = null;
            if (
              disposed ||
              sessionFinalized ||
              session.dispatchState === 'terminal' ||
              session.discardPreview ||
              isPendingOrFailedBackendCancel(identity.requestId) ||
              requestTerminals.has(identity.requestId)
            ) {
              return;
            }
            handleMissingTerminal(boundGeneration, identity);
          }, effectiveTerminalGraceMs);
        })
        .catch((err) => {
          clearSessionTerminalGraceTimer(session);
          handleTransportFailure(boundGeneration, identity, err);
        })
        .finally(() => {
          if (
            activeTransportRequestId === request.requestId &&
            (!dispatchedToBackend ||
              session.dispatchState === 'terminal' ||
              sessionFinalized)
          ) {
            activeTransportInFlight = false;
            activeTransport = null;
            activeTransportRequestId = null;
          }
        });
    };

    try {
      const maybeChannel = createChannelFn(
        (frame) => {
          if (session.dispatchState === 'terminal') {
            return;
          }
          if (session.discardPreview) {
            handleDiscardedInFlightFrame(session, frame);
            return;
          }
          sessionFrameHandler(frame);
        },
        {
          requestId: request.requestId,
          operationId: request.operationId,
        },
      );

      if (isPromiseLikeChannel(maybeChannel)) {
        void maybeChannel
          .then((channel) => {
            startTransportWithChannel(channel);
          })
          .catch((err) => {
            handleTransportFailure(boundGeneration, identity, err);
          });
      } else {
        startTransportWithChannel(maybeChannel);
      }
    } catch (err) {
      handleTransportFailure(boundGeneration, identity, err);
    }

    return {
      started: true,
      request,
      identity,
      done,
    };
  }

  /** 重新生成 AI 提交信息：若已有进行中请求则先取消底层旧请求，再以全新 requestId 启动新请求 */
  function regenerateAiCommitMessage(
    params: StartAiGenerationParams,
    options?: Omit<StartAiGenerationOptions, 'replaceActive'>,
  ): AiGenerationHandle {
    return startAiGeneration(params, {
      ...options,
      replaceActive: true,
    });
  }

  /** 主动中止进行中的 AI 流式预览（保留用户草稿与已收预览文本，同时禁止采纳该已取消预览） */
  function cancelAiStream(reason: AiStreamCancelReason = 'user_cancel'): void {
    terminateActiveStream(reason);
  }

  /** 重试先前失败的底层取消请求：无参时优先精准绑定 lastCancelErrorRequestId（10E P0-05） */
  function retryCancelAiGeneration(
    requestId?: string,
    transportOverride?: AiGenerationTransport,
  ): Promise<AiCancelRetryResult> {
    const targetId =
      requestId && requestId.trim().length > 0
        ? requestId.trim()
        : (lastCancelErrorRequestId ??
            lastCancelRecord?.requestId ??
            activeStream?.requestId ??
            '');
    if (targetId.length === 0) {
      return Promise.resolve({
        ok: false,
        requestId: null,
        operationId: null,
        status: 'not_found',
        attempts: 0,
        error: null,
        phase: 'none',
        backendConfirmed: false,
      });
    }
    const prevRecord = cancelStatuses.get(targetId);
    const prevLifecycle = cancelLifecycles.get(targetId);
    const boundOperationId =
      prevRecord?.operationId ??
      prevLifecycle?.operationId ??
      (activeStream?.requestId === targetId ? activeStream.operationId : null);

    if (succeededCancelRequestIds.has(targetId)) {
      return Promise.resolve({
        ok: true,
        requestId: targetId,
        operationId: boundOperationId,
        status: 'succeeded',
        attempts: prevRecord?.attempts ?? 1,
        error: null,
        phase: 'cancelled',
        backendConfirmed: true,
        dispatchState: 'terminal',
      });
    }
    const existingTerminal = requestTerminals.get(targetId);
    if (existingTerminal !== undefined) {
      const isCancelledTerminal = existingTerminal.terminal === 'cancelled';
      return Promise.resolve({
        ok: true,
        requestId: targetId,
        operationId: boundOperationId ?? existingTerminal.operationId,
        status: 'succeeded',
        attempts: prevRecord?.attempts ?? 0,
        error: null,
        phase: isCancelledTerminal ? 'cancelled' : 'local_discarded',
        backendConfirmed: isCancelledTerminal,
        dispatchState: 'terminal',
      });
    }
    const existingInFlight = inFlightBackendCancelPromises.get(targetId);
    if (existingInFlight !== undefined) {
      return existingInFlight;
    }
    const transport =
      transportOverride ??
      failedCancelTransports.get(targetId) ??
      trackedSessions.get(targetId)?.transport ??
      (activeTransportRequestId === targetId ? activeTransport : null) ??
      defaultAiTransport;
    return requestBackendCancel(targetId, transport, {
      operationId: boundOperationId,
      repoId: prevRecord?.repoId ?? prevLifecycle?.repoId ?? repoId,
      windowId: prevRecord?.windowId ?? prevLifecycle?.windowId ?? windowId,
      reason: prevLifecycle?.reason ?? 'user_cancel',
    });
  }

  /** 将 AiCancelRetryResult 转为停止操作对外暴露的统一结构化取消结果 */
  function toStopGenerationResult(
    retryRes: AiCancelRetryResult,
    fallbackRequestId: string | null,
    fallbackOperationId: string | null,
    localDiscarded: boolean,
  ): AiStopGenerationResult {
    const backendConfirmed =
      retryRes.backendConfirmed ?? (retryRes.ok && retryRes.status === 'succeeded');
    const resolvedPhase: AiCancelLifecyclePhase =
      retryRes.phase ??
      (backendConfirmed
        ? 'cancelled'
        : retryRes.status === 'failed'
          ? 'cancel_failed'
          : retryRes.status === 'in_flight'
            ? 'cancelling'
            : localDiscarded
              ? 'local_discarded'
              : 'none');
    return {
      ok: retryRes.ok,
      requestId: retryRes.requestId ?? fallbackRequestId,
      operationId: retryRes.operationId ?? fallbackOperationId,
      status: retryRes.status,
      attempts: retryRes.attempts,
      error: retryRes.error,
      phase: resolvedPhase,
      localDiscarded,
      backendConfirmed,
      cancelledBeforeInvoke: false,
      dispatchState:
        retryRes.dispatchState ??
        (fallbackRequestId !== null
          ? requestDispatchStates.get(fallbackRequestId)
          : undefined),
    };
  }

  /** 停止当前进行中的 AI 生成并返回结构化取消结果（调用方据此更新 UI 与 Activity 真实状态，10E P0-05 / P0-06 / 10I P0-09） */
  async function stopAiGeneration(
    reason: AiStreamCancelReason = 'user_cancel',
    options?: StopAiGenerationOptions,
  ): Promise<AiStopGenerationResult> {
    const prevRequestId = activeStream?.requestId ?? null;
    const prevOperationId = activeStream?.operationId ?? null;
    const wasStreaming = streamPhase === 'streaming' && !terminalSeen;
    const prevTrackedSession =
      prevRequestId !== null ? (trackedSessions.get(prevRequestId) ?? null) : null;
    const dispatchStateBeforeCancel =
      prevTrackedSession?.dispatchState ??
      (prevRequestId !== null ? (requestDispatchStates.get(prevRequestId) ?? null) : null);
    const hadBoundTransport =
      prevTrackedSession !== null ||
      (activeTransport !== null &&
        (activeTransportRequestId === prevRequestId || activeTransportInFlight));

    terminateActiveStream(reason);

    if (prevRequestId === null) {
      return {
        ok: true,
        requestId: null,
        operationId: null,
        status: 'idle',
        attempts: 0,
        error: null,
        phase: 'none',
        localDiscarded: false,
        backendConfirmed: false,
        cancelledBeforeInvoke: false,
      };
    }

    // 10I P0-09：uninvoked 取消直接本地收口，绝不伪造后端确认也不产生无谓取消失败
    if (
      wasStreaming &&
      prevTrackedSession !== null &&
      dispatchStateBeforeCancel === 'uninvoked'
    ) {
      return {
        ok: true,
        requestId: prevRequestId,
        operationId: prevOperationId,
        status: 'succeeded',
        attempts: 0,
        error: null,
        phase: 'cancelled',
        localDiscarded: true,
        backendConfirmed: false,
        cancelledBeforeInvoke: true,
        dispatchState: 'uninvoked',
      };
    }

    const inFlight = inFlightBackendCancelPromises.get(prevRequestId);
    if (inFlight !== undefined) {
      const settled = await inFlight;
      return toStopGenerationResult(settled, prevRequestId, prevOperationId, true);
    }

    if (succeededCancelRequestIds.has(prevRequestId)) {
      const existing = cancelStatuses.get(prevRequestId);
      return {
        ok: true,
        requestId: prevRequestId,
        operationId: existing?.operationId ?? prevOperationId,
        status: 'succeeded',
        attempts: existing?.attempts ?? 1,
        error: null,
        phase: 'cancelled',
        localDiscarded: true,
        backendConfirmed: true,
        cancelledBeforeInvoke: false,
        dispatchState: 'terminal',
      };
    }

    const prevStatus = cancelStatuses.get(prevRequestId);
    if (prevStatus?.status === 'failed') {
      if (options?.retryFailed === true) {
        const retried = await retryCancelAiGeneration(prevRequestId);
        return toStopGenerationResult(retried, prevRequestId, prevOperationId, true);
      }
      return {
        ok: false,
        requestId: prevRequestId,
        operationId: prevStatus.operationId ?? prevOperationId,
        status: 'failed',
        attempts: prevStatus.attempts,
        error: prevStatus.error,
        phase: 'cancel_failed',
        localDiscarded: true,
        backendConfirmed: false,
        cancelledBeforeInvoke: false,
        dispatchState: requestDispatchStates.get(prevRequestId) ?? 'in_flight',
      };
    }

    // 无底层传输层的纯本地流会话：完成本地废弃，但不伪造 backendConfirmed
    if (wasStreaming && !hadBoundTransport) {
      return {
        ok: true,
        requestId: prevRequestId,
        operationId: prevOperationId,
        status: 'succeeded',
        attempts: 0,
        error: null,
        phase: 'local_discarded',
        localDiscarded: true,
        backendConfirmed: false,
        cancelledBeforeInvoke: true,
        dispatchState: 'uninvoked',
      };
    }

    const lifecycle = cancelLifecycles.get(prevRequestId);
    return {
      ok: lifecycle?.phase !== 'cancel_failed',
      requestId: prevRequestId,
      operationId: lifecycle?.operationId ?? prevOperationId,
      status:
        lifecycle?.backendConfirmed || lifecycle?.cancelledBeforeInvoke
          ? 'succeeded'
          : 'idle',
      attempts: lifecycle?.attempts ?? 0,
      error: lifecycle?.error ?? null,
      phase: lifecycle?.phase ?? 'local_discarded',
      localDiscarded: lifecycle?.localDiscarded ?? wasStreaming,
      backendConfirmed: lifecycle?.backendConfirmed ?? false,
      cancelledBeforeInvoke: lifecycle?.cancelledBeforeInvoke ?? false,
      dispatchState:
        lifecycle?.dispatchState ?? requestDispatchStates.get(prevRequestId),
    };
  }

  /** 查询指定 requestId 的底层派发阶段（uninvoked / in_flight / terminal，10I P0-09） */
  function getRequestDispatchState(requestId: string): AiRequestDispatchState | null {
    return (
      trackedSessions.get(requestId)?.dispatchState ??
      requestDispatchStates.get(requestId) ??
      null
    );
  }

  /** 查询指定或当前请求是否已开启 discardPreview（10I P0-09） */
  function isPreviewDiscarded(requestId?: string): boolean {
    if (requestId !== undefined) {
      const tracked = trackedSessions.get(requestId);
      if (tracked !== undefined) {
        return tracked.discardPreview;
      }
      return cancelLifecycles.get(requestId)?.localDiscarded ?? false;
    }
    return discardPreview;
  }

  /** 查询指定 requestId 的唯一终态记录（未终结、不存在或已超出有界保留上限返回 null） */
  function getRequestTerminal(requestId: string): AiStreamTerminalRecord | null {
    return requestTerminals.get(requestId) ?? null;
  }

  /** 查询指定 requestId 的底层取消调用状态与失败详情（可观测，P0-05） */
  function getCancelStatus(requestId: string): AiCancelStatusRecord | null {
    return cancelStatuses.get(requestId) ?? null;
  }

  /** 查询指定 requestId 的取消确认生命周期状态（区分本地废弃 / 取消请求中 / 底层已确认 / 取消失败，10E P0-06） */
  function getCancelLifecycle(requestId: string): AiCancelLifecycleEvent | null {
    return cancelLifecycles.get(requestId) ?? null;
  }

  /** 显式将有效 AI 预览内容采纳回用户草稿，递增 draftRevision 并清理预览区；已失效/取消/失败预览一律拒绝 */
  function adoptAiPreview(): boolean {
    if (!canAdoptPreview) {
      return false;
    }

    const parsed =
      previewSubject.length > 0 || previewBody.length > 0
        ? { subject: previewSubject, body: previewBody }
        : parseCommitMessagePreview(streamBuffer);

    if (parsed.subject.length === 0 && parsed.body.length === 0) {
      return false;
    }

    preGenerationDraft = null;
    if (streamPhase === 'streaming') {
      terminateActiveStream('adopted');
    }

    subject = parsed.subject;
    body = parsed.body;
    draftRevision += 1;
    clearPreviewState();
    persistCurrentSlot();
    return true;
  }

  /** 放弃当前 AI 预览并重置预览区（完整保留用户原草稿） */
  function dismissAiPreview(): void {
    if (streamPhase === 'streaming') {
      terminateActiveStream('dismissed');
    }
    clearPreviewState();
  }

  /** 逐帧回放后端 `IpcStreamFrame` 数组到当前流会话 */
  function replayStreamFrames(
    frames: readonly unknown[],
    context?: AiStreamFrameContext,
  ): boolean[] {
    const acceptedResults: boolean[] = [];
    for (const item of frames) {
      if (!isIpcStreamFrame(item)) {
        acceptedResults.push(false);
        continue;
      }
      acceptedResults.push(applyStreamFrame(item, context));
    }
    return acceptedResults;
  }

  /** 解析后端 Rust 序列化出的 `IpcStreamFrame[]` JSON 文本并逐帧回放到当前流会话 */
  function replayStreamFramesJson(
    jsonText: string,
    context?: AiStreamFrameContext,
  ): boolean[] {
    let parsed: unknown;
    try {
      parsed = JSON.parse(jsonText);
    } catch (err) {
      const serializationErr: AppError = {
        code: 'SerializationError',
        message: `Invalid stream frames JSON: ${err instanceof Error ? err.message : String(err)}`,
        retryable: false,
        details: null,
      };
      throw serializationErr;
    }

    if (!Array.isArray(parsed)) {
      const serializationErr: AppError = {
        code: 'SerializationError',
        message: 'Expected a JSON array of IpcStreamFrame objects.',
        retryable: false,
        details: null,
      };
      throw serializationErr;
    }

    return replayStreamFrames(parsed, context);
  }

  /** 处理来自后端 `repo_commit` 事件通道的实时脱敏 Hook 输出行 */
  function applyCommitHookOutputEvent(
    event: unknown,
    expectedRepoId: string,
    expectedOperationId: string,
    expectedGeneration: number,
  ): boolean {
    if (!isCommitHookOutputEvent(event)) {
      return false;
    }
    if (
      expectedGeneration !== repoSwitchGeneration ||
      repoId !== expectedRepoId ||
      activeCommitOperationId !== expectedOperationId ||
      event.repoId !== expectedRepoId ||
      event.operationId !== expectedOperationId
    ) {
      return false;
    }
    if (event.seq <= lastHookEventSeq) {
      return false;
    }
    lastHookEventSeq = event.seq;
    hookLogs = [...hookLogs, sanitizeAiErrorMessage(event.line)];
    persistCurrentSlot();
    return true;
  }

  /** 向当前仓库槽的 Hook 活动日志追加实时脱敏输出行 */
  function appendHookLog(line: string): void {
    hookLogs = [...hookLogs, sanitizeAiErrorMessage(line)];
    persistCurrentSlot();
  }

  /** 清空当前仓库槽的 Hook 输出日志 */
  function clearHookLogs(): void {
    hookLogs = [];
    persistCurrentSlot();
  }

  /** 清除最近一次提交错误与 stderr 面板 */
  function clearError(): void {
    lastError = null;
    lastErrorStderr = null;
    persistCurrentSlot();
  }

  /** 将已拉取的最新快照同步应用到当前仓库槽，并判定是否满足待确认版本门槛 */
  function applyRefreshedSnapshot(nextSnapshot: RepoSnapshot): boolean {
    if (repoId === null || nextSnapshot.repoId !== repoId) {
      return false;
    }

    refreshedSnapshot = nextSnapshot;
    if (
      minRequiredStateVersion === null ||
      nextSnapshot.stateVersion > minRequiredStateVersion
    ) {
      minRequiredStateVersion = nextSnapshot.stateVersion;
    }
    if (
      minRequiredIndexVersion === null ||
      nextSnapshot.indexVersion > minRequiredIndexVersion
    ) {
      minRequiredIndexVersion = nextSnapshot.indexVersion;
    }

    if (knownIndexVersion !== nextSnapshot.indexVersion) {
      onIndexVersionChanged(nextSnapshot.indexVersion);
    }
    syncRepoMetadata(nextSnapshot);
    onHeadOidChanged(nextSnapshot.headOid);

    if (requiresRefreshReview) {
      const targetState = pendingLatestVersions?.stateVersion ?? null;
      const targetIndex = pendingLatestVersions?.indexVersion ?? null;
      const meetsState =
        targetState === null || nextSnapshot.stateVersion >= targetState;
      const meetsIndex =
        targetIndex === null || nextSnapshot.indexVersion >= targetIndex;
      if (meetsState && meetsIndex) {
        snapshotAppliedForReview = true;
        pendingLatestVersions = {
          stateVersion: nextSnapshot.stateVersion,
          indexVersion: nextSnapshot.indexVersion,
        };
      }
    }

    persistCurrentSlot();
    return true;
  }

  /** 用户已审阅最新刷新后的仓库/暂存快照，允许使用最新版本重试提交（尚未应用最新快照时返回 false） */
  function acknowledgeSnapshotRefresh(): boolean {
    if (!requiresRefreshReview) {
      return true;
    }
    if (!snapshotAppliedForReview) {
      return false;
    }
    requiresRefreshReview = false;
    pendingLatestVersions = null;
    snapshotAppliedForReview = false;
    persistCurrentSlot();
    return true;
  }

  /** 主动拉取并应用当前仓库的最新快照（用于 Hook 拒绝或 StaleState 后的用户手动重试刷新） */
  async function refreshLatestSnapshot(
    refresher?: SnapshotRefresher,
    onApplied?: SnapshotApplier,
  ): Promise<RepoSnapshot | null> {
    if (repoId === null) {
      return null;
    }
    const effectiveRefresher =
      refresher ??
      defaultRefreshSnapshot ??
      (isTauriRuntime() || getIpcTransportAdapter() !== null
        ? invokeRepoGetSnapshot
        : null);
    if (effectiveRefresher === null) {
      return null;
    }

    const capturedRepoId = repoId;
    const capturedGeneration = repoSwitchGeneration;
    refreshInFlight = true;
    try {
      const latestSnap = await effectiveRefresher(capturedRepoId);
      if (
        capturedGeneration !== repoSwitchGeneration ||
        repoId !== capturedRepoId ||
        latestSnap.repoId !== capturedRepoId
      ) {
        return null;
      }
      applyRefreshedSnapshot(latestSnap);
      const applier = onApplied ?? defaultOnSnapshotRefreshed;
      applier?.(latestSnap);
      return latestSnap;
    } catch {
      return null;
    } finally {
      if (capturedGeneration === repoSwitchGeneration && repoId === capturedRepoId) {
        refreshInFlight = false;
      }
    }
  }

  /** 执行 Git 提交：强校验仓库归属与最新版本确认门槛，在途切仓明确返回 stale，失败与 Hook 拒绝完整保稿并刷新快照 */
  async function commit(
    params: DraftCommitParams,
    executor: CommitExecutor = invokeRepoCommit,
    options?: DraftCommitOptions,
  ): Promise<DraftCommitResult> {
    if (submitting) {
      const busyError: AppError = {
        code: 'InvalidInput',
        message: '提交操作正在进行中，请稍候完成。',
        retryable: false,
        details: null,
      };
      return {
        ok: false,
        stale: false,
        snapshot: null,
        error: busyError,
        request: null,
      };
    }

    if (params.repoId.trim().length === 0) {
      const missingRepoErr: AppError = {
        code: 'InvalidInput',
        message: '未选择有效仓库，无法执行提交。',
        retryable: false,
        details: null,
      };
      lastError = missingRepoErr;
      lastErrorStderr = null;
      persistCurrentSlot();
      return {
        ok: false,
        stale: false,
        snapshot: null,
        error: missingRepoErr,
        request: null,
      };
    }

    // P1-11：强制校验目标仓库与当前激活草稿槽完全一致，杜绝跨仓借稿或串仓提交
    if (repoId === null || params.repoId !== repoId) {
      const repoMismatchErr: AppError = {
        code: 'InvalidInput',
        message: `提交目标仓库 (${params.repoId}) 与当前草稿绑定仓库 (${repoId ?? '未绑定'}) 不一致，已拒绝提交以防止跨仓误提交。`,
        retryable: false,
        details: {
          requestedRepoId: params.repoId,
          activeRepoId: repoId,
        },
      };
      return {
        ok: false,
        stale: false,
        snapshot: null,
        error: repoMismatchErr,
        request: null,
      };
    }

    // P1-14：Hook 拒绝或 StaleState 变更后，未应用并确认最新快照前禁止盲目重试
    if (requiresRefreshReview) {
      const reviewErr: AppError = {
        code: 'StaleState',
        message: snapshotAppliedForReview
          ? '最新仓库快照已刷新，请先确认暂存变更后再重试提交。'
          : '仓库或暂存区已在外部或 Hook 执行中变化，请先刷新并确认最新快照后再重试提交。',
        retryable: true,
        details: {
          requiresRefreshReview: true,
          snapshotAppliedForReview,
          pendingLatestVersions,
        },
        latestStateVersion: pendingLatestVersions?.stateVersion ?? undefined,
        latestIndexVersion: pendingLatestVersions?.indexVersion ?? undefined,
      };
      lastError = reviewErr;
      persistCurrentSlot();
      return {
        ok: false,
        stale: false,
        snapshot: null,
        error: reviewErr,
        request: null,
      };
    }

    // 即使确认后，也绝不允许继续使用落后于已知最新版本的旧版本盲目提交
    if (
      (minRequiredStateVersion !== null &&
        params.stateVersion < minRequiredStateVersion) ||
      (minRequiredIndexVersion !== null &&
        params.indexVersion < minRequiredIndexVersion)
    ) {
      const outdatedErr: AppError = {
        code: 'StaleState',
        message: '提交使用的仓库快照版本已落后于最新已知版本，请使用最新快照重试提交。',
        retryable: true,
        details: {
          requestedStateVersion: params.stateVersion,
          requestedIndexVersion: params.indexVersion,
          minRequiredStateVersion,
          minRequiredIndexVersion,
        },
        latestStateVersion: minRequiredStateVersion ?? undefined,
        latestIndexVersion: minRequiredIndexVersion ?? undefined,
      };
      lastError = outdatedErr;
      persistCurrentSlot();
      return {
        ok: false,
        stale: false,
        snapshot: null,
        error: outdatedErr,
        request: null,
      };
    }

    if (amend) {
      if (params.expectedHeadOid !== undefined) {
        const normalizedExpectedHead = normalizeOid(params.expectedHeadOid);
        if (
          (hasKnownHeadOid && normalizedExpectedHead !== knownHeadOid) ||
          (!hasKnownHeadOid &&
            amendBaseline !== null &&
            normalizedExpectedHead !== amendBaseline.headOid)
        ) {
          onHeadOidChanged(normalizedExpectedHead);
        }
      }

      const readiness = evaluateAmendReadiness();
      if (!readiness.ready) {
        const isDriftOrMismatch =
          amendTargetConfirmationRequired ||
          (amendBaseline !== null &&
            (amendBaseline.repoId !== repoId ||
              (hasKnownHeadOid &&
                (knownHeadOid === null || amendBaseline.headOid !== knownHeadOid))));
        const amendNotReadyErr: AppError = {
          code: isDriftOrMismatch
            ? 'StaleState'
            : knownConflictCount > 0
              ? 'RepoConflict'
              : 'InvalidInput',
          message:
            readiness.reason ??
            'Amend 基准尚未就绪或 HEAD 已发生变化，请先重新加载并确认 Amend 目标后再提交。',
          retryable: amendBaselineLoading || isDriftOrMismatch,
          details: {
            reason: amendBaselineLoading
              ? 'amend_baseline_loading'
              : amendTargetConfirmationRequired
                ? 'amend_target_confirmation_required'
                : amendBaseline === null
                  ? 'amend_baseline_missing'
                  : 'amend_not_allowed',
            headKind: knownHeadKind,
            operationKind: knownOperationKind,
            conflictCount: knownConflictCount,
            driftedFromHeadOid: amendDriftedFromHeadOid,
            knownHeadOid,
            baselineHeadOid: amendBaseline?.headOid ?? null,
          },
        };
        lastError = amendNotReadyErr;
        lastErrorStderr = null;
        persistCurrentSlot();
        return {
          ok: false,
          stale: false,
          snapshot: null,
          error: amendNotReadyErr,
          request: null,
        };
      }
    }

    if (subject.trim().length === 0) {
      const emptySubjectErr: AppError = {
        code: 'InvalidInput',
        message: '提交标题（Subject）不能为空。',
        retryable: false,
        details: null,
      };
      lastError = emptySubjectErr;
      lastErrorStderr = null;
      persistCurrentSlot();
      return {
        ok: false,
        stale: false,
        snapshot: null,
        error: emptySubjectErr,
        request: null,
      };
    }

    const operationId =
      params.operationId && params.operationId.trim().length > 0
        ? params.operationId.trim()
        : createCommitOperationId(params.repoId);

    // 原文透传 subject / body，绝不按 50/72 截断
    const request: CommitRequest = {
      repoId: params.repoId,
      subject,
      body,
      amend,
      noVerify,
      operationId,
      expectedStateVersion: params.stateVersion,
      expectedIndexVersion: params.indexVersion,
    };

    const capturedRepoId = repoId;
    const capturedGeneration = repoSwitchGeneration;
    submitting = true;
    lastError = null;
    lastErrorStderr = null;
    hookLogs = [];
    activeCommitOperationId = operationId;
    lastHookEventSeq = 0;
    persistCurrentSlot();

    try {
      options?.onCommitStart?.({
        repoId: capturedRepoId,
        operationId,
        request,
      });
    } catch {
      // 隔离外部观测回调异常，避免阻断提交执行
    }

    // 订阅后端实时脱敏 Hook 输出事件（非阻塞启动，确保 executor 同步触发且 finally 必然释放监听）
    let unlistenHook: UnlistenFn | null = null;
    let hookSubscriptionDisposed = false;
    void listenIpcEvent<CommitHookOutputEvent>(
      REPO_COMMIT_HOOK_OUTPUT_EVENT,
      (envelope) => {
        if (hookSubscriptionDisposed) {
          return;
        }
        applyCommitHookOutputEvent(
          envelope.payload,
          capturedRepoId,
          operationId,
          capturedGeneration,
        );
      },
    )
      .then((unlisten) => {
        if (hookSubscriptionDisposed) {
          unlisten();
        } else {
          unlistenHook = unlisten;
        }
      })
      .catch(() => {
        // 降级环境无法订阅事件时不影响提交主流程
      });

    let settledResult: DraftCommitResult | null = null;

    try {
      const nextSnapshot = await executor(request);

      // P1-12：在途提交期间若发生切仓、重置或返回错仓快照，明确返回 stale=true 且绝不携带旧仓成功结果
      if (
        capturedGeneration !== repoSwitchGeneration ||
        repoId !== capturedRepoId ||
        nextSnapshot.repoId !== capturedRepoId
      ) {
        settledResult = {
          ok: false,
          stale: true,
          snapshot: null,
          error: null,
          request,
        };
        return settledResult;
      }

      // P1-15：提交成功清空草稿前，无论 indexVersion 是否改变，均主动终止并取消在途 AI 会话
      preGenerationDraft = null;
      directAppliedFields = { subject: false, body: false };
      if (streamPhase === 'streaming') {
        terminateActiveStream('committed');
      } else if (activeStream !== null || streamPhase !== 'idle') {
        invalidateExistingPreview('committed');
      }

      submitting = false;
      subject = '';
      body = '';
      amend = false;
      preAmendDraft = null;
      amendBaseline = null;
      amendBaselineError = null;
      amendBaselineLoading = false;
      amendBaselineApplied = false;
      amendDraftModifiedFields = { subject: false, body: false };
      amendTargetConfirmationRequired = false;
      amendDriftedFromHeadOid = null;
      amendBaselineAttempted = false;
      amendBaselineRequestSeq += 1;
      amendRiskReverifySeq += 1;
      noVerify = false;
      lastError = null;
      lastErrorStderr = null;
      requiresRefreshReview = false;
      pendingLatestVersions = null;
      snapshotAppliedForReview = false;
      refreshedSnapshot = nextSnapshot;
      knownHeadKind = nextSnapshot.headKind;
      knownOperationKind = nextSnapshot.operationKind;
      knownConflictCount = nextSnapshot.conflictCount;
      if (
        minRequiredStateVersion === null ||
        nextSnapshot.stateVersion > minRequiredStateVersion
      ) {
        minRequiredStateVersion = nextSnapshot.stateVersion;
      }
      if (
        minRequiredIndexVersion === null ||
        nextSnapshot.indexVersion > minRequiredIndexVersion
      ) {
        minRequiredIndexVersion = nextSnapshot.indexVersion;
      }
      draftRevision += 1;
      onHeadOidChanged(nextSnapshot.headOid);
      onIndexVersionChanged(nextSnapshot.indexVersion);
      persistCurrentSlot();

      settledResult = {
        ok: true,
        stale: false,
        snapshot: nextSnapshot,
        error: null,
        request,
      };
      return settledResult;
    } catch (err) {
      const normalized = normalizeAndSanitizeError(err);

      // P1-12：在途失败若已切换仓库或代际变化，明确标记 stale=true，绝不污染当前激活仓库
      if (capturedGeneration !== repoSwitchGeneration || repoId !== capturedRepoId) {
        settledResult = {
          ok: false,
          stale: true,
          snapshot: null,
          error: null,
          request,
        };
        return settledResult;
      }

      lastError = normalized;

      const stderrRaw = extractErrorStderr(normalized);
      const stderrText = stderrRaw !== null ? sanitizeAiErrorMessage(stderrRaw) : null;
      lastErrorStderr = stderrText;
      const stderrLines = extractHookLogLines(stderrText);
      if (stderrLines.length > 0) {
        if (hookLogs.length === 0) {
          hookLogs = stderrLines;
        } else {
          const existing = new Set(hookLogs);
          const extra = stderrLines.filter((line) => !existing.has(line));
          if (extra.length > 0) {
            hookLogs = [...hookLogs, ...extra];
          }
        }
      }

      const latestState = isFiniteNumber(normalized.latestStateVersion)
        ? normalized.latestStateVersion
        : null;
      const latestIndex = isFiniteNumber(normalized.latestIndexVersion)
        ? normalized.latestIndexVersion
        : null;

      if (latestIndex !== null) {
        onIndexVersionChanged(latestIndex);
      }

      if (
        latestState !== null &&
        (minRequiredStateVersion === null || latestState > minRequiredStateVersion)
      ) {
        minRequiredStateVersion = latestState;
      }
      if (
        latestIndex !== null &&
        (minRequiredIndexVersion === null || latestIndex > minRequiredIndexVersion)
      ) {
        minRequiredIndexVersion = latestIndex;
      }

      const isStaleError = normalized.code === 'StaleState';
      const isHookError = normalized.code === 'HookFailed';
      const isCancelledError = normalized.code === 'Cancelled';
      const hasHigherErrorVersion =
        (latestState !== null && latestState > params.stateVersion) ||
        (latestIndex !== null && latestIndex > params.indexVersion);

      if (isStaleError || hasHigherErrorVersion) {
        requiresRefreshReview = true;
        snapshotAppliedForReview = false;
        pendingLatestVersions = {
          stateVersion: latestState,
          indexVersion: latestIndex,
        };
      }

      let refreshedSnap: RepoSnapshot | null = null;
      if (isStaleError || isHookError || isCancelledError) {
        const refresher =
          options?.refreshSnapshot ??
          defaultRefreshSnapshot ??
          (isTauriRuntime() || getIpcTransportAdapter() !== null
            ? invokeRepoGetSnapshot
            : null);

        if (refresher !== null) {
          refreshInFlight = true;
          try {
            const fetched = await refresher(capturedRepoId);
            if (
              capturedGeneration !== repoSwitchGeneration ||
              repoId !== capturedRepoId
            ) {
              settledResult = {
                ok: false,
                stale: true,
                snapshot: null,
                error: null,
                request,
                refreshedSnapshot: null,
              };
              return settledResult;
            }

            if (fetched.repoId === capturedRepoId) {
              refreshedSnap = fetched;
              const snapAdvanced =
                fetched.stateVersion > params.stateVersion ||
                fetched.indexVersion > params.indexVersion;

              if (
                minRequiredStateVersion === null ||
                fetched.stateVersion > minRequiredStateVersion
              ) {
                minRequiredStateVersion = fetched.stateVersion;
              }
              if (
                minRequiredIndexVersion === null ||
                fetched.indexVersion > minRequiredIndexVersion
              ) {
                minRequiredIndexVersion = fetched.indexVersion;
              }
              syncRepoMetadata(fetched);
              onHeadOidChanged(fetched.headOid);
              onIndexVersionChanged(fetched.indexVersion);
              refreshedSnapshot = fetched;

              if (isStaleError || hasHigherErrorVersion || snapAdvanced) {
                requiresRefreshReview = true;
                const resolvedState =
                  latestState !== null
                    ? Math.max(fetched.stateVersion, latestState)
                    : fetched.stateVersion;
                const resolvedIndex =
                  latestIndex !== null
                    ? Math.max(fetched.indexVersion, latestIndex)
                    : fetched.indexVersion;
                pendingLatestVersions = {
                  stateVersion: resolvedState,
                  indexVersion: resolvedIndex,
                };
                snapshotAppliedForReview =
                  fetched.stateVersion >= resolvedState &&
                  fetched.indexVersion >= resolvedIndex;
              }

              const applier =
                options?.onSnapshotRefreshed ?? defaultOnSnapshotRefreshed;
              applier?.(fetched);
            }
          } catch {
            if (
              capturedGeneration !== repoSwitchGeneration ||
              repoId !== capturedRepoId
            ) {
              settledResult = {
                ok: false,
                stale: true,
                snapshot: null,
                error: null,
                request,
                refreshedSnapshot: null,
              };
              return settledResult;
            }
            if (isStaleError || hasHigherErrorVersion) {
              requiresRefreshReview = true;
              snapshotAppliedForReview = false;
            }
          } finally {
            if (
              capturedGeneration === repoSwitchGeneration &&
              repoId === capturedRepoId
            ) {
              refreshInFlight = false;
            }
          }
        }
      }

      submitting = false;
      persistCurrentSlot();

      // 失败与 Hook 拒绝时绝不清空 subject / body，供用户确认最新暂存内容与修复后重试
      settledResult = {
        ok: false,
        stale: false,
        snapshot: null,
        error: normalized,
        request,
        refreshedSnapshot: refreshedSnap,
      };
      return settledResult;
    } finally {
      hookSubscriptionDisposed = true;
      // 监听句柄在异步回调中赋值，这里经局部变量读取以避免控制流窄化为 never
      const hookUnlistenRef: { current: UnlistenFn | null } = { current: unlistenHook };
      if (hookUnlistenRef.current !== null) {
        hookUnlistenRef.current();
        unlistenHook = null;
      }
      if (capturedGeneration === repoSwitchGeneration && repoId === capturedRepoId) {
        activeCommitOperationId = null;
        submitting = false;
        refreshInFlight = false;
      }
      if (settledResult !== null) {
        try {
          options?.onCommitSettled?.({
            repoId: capturedRepoId,
            operationId,
            result: settledResult,
          });
        } catch {
          // 隔离外部观测回调异常
        }
      }
    }
  }

  /** 请求取消当前在途 Git 提交（P0-06：走真实后端取消令牌链路，绝不本地伪造已取消） */
  async function cancelActiveCommit(
    canceller: CommitOperationCanceller = invokeCancelOperation,
  ): Promise<boolean> {
    if (!submitting || activeCommitOperationId === null || repoId === null) {
      return false;
    }
    const targetOpId = activeCommitOperationId;
    const targetRepoId = repoId;
    await canceller(targetOpId, targetRepoId);
    return true;
  }

  /** 切换仓库时封存原仓独立草稿槽并恢复目标仓草稿槽，同时立即作废进行中的流式预览与旧仓在途提交 */
  function resetForRepoSwitch(
    newRepoId: string | null,
    nextIndexVersion?: number | null,
    nextHeadOid?: string | null,
  ): void {
    if (newRepoId === repoId) {
      if (isFiniteNumber(nextIndexVersion)) {
        if (knownIndexVersion === null) {
          knownIndexVersion = nextIndexVersion;
          persistCurrentSlot();
        } else if (knownIndexVersion !== nextIndexVersion) {
          onIndexVersionChanged(nextIndexVersion);
        }
      }
      if (nextHeadOid !== undefined) {
        onHeadOidChanged(nextHeadOid);
      }
      return;
    }

    // 先中止进行中的 AI 流（direct 模式下先恢复原仓原稿，并立即取消底层请求），再封存原仓草稿槽，确保 A->B->A 零丢稿且绝不串仓
    if (streamPhase === 'streaming') {
      terminateActiveStream('repo_switch');
    } else if (activeStream !== null || streamPhase !== 'idle') {
      invalidateExistingPreview('repo_switch');
    }
    persistCurrentSlot();

    repoSwitchGeneration += 1;
    amendBaselineRequestSeq += 1;
    amendRiskReverifySeq += 1;
    amendBaselineLoading = false;
    clearPreviewState();

    submitting = false;
    refreshInFlight = false;
    activeCommitOperationId = null;
    lastHookEventSeq = 0;
    repoId = newRepoId;

    if (newRepoId === null) {
      loadSlotIntoState(createEmptyRepoSlot());
      return;
    }

    const normalizedNextHeadOid =
      nextHeadOid !== undefined ? normalizeOid(nextHeadOid) : null;
    const nextHasHeadOid = nextHeadOid !== undefined;

    let targetSlot = repoSlots.get(newRepoId);
    if (targetSlot === undefined) {
      targetSlot = createEmptyRepoSlot({
        knownIndexVersion: isFiniteNumber(nextIndexVersion) ? nextIndexVersion : null,
        knownHeadOid: normalizedNextHeadOid,
        hasKnownHeadOid: nextHasHeadOid,
      });
      repoSlots.set(newRepoId, targetSlot);
    }

    loadSlotIntoState(targetSlot);
    let slotUpdated = false;
    if (isFiniteNumber(nextIndexVersion)) {
      knownIndexVersion = nextIndexVersion;
      slotUpdated = true;
    }
    if (nextHasHeadOid) {
      // 切仓回切原仓时检测离开期间 HEAD 是否已经发生外部漂移（R1-P1-01）
      const prevSlotHeadOid = knownHeadOid;
      const headChangedWhileAway =
        (hasKnownHeadOid && prevSlotHeadOid !== normalizedNextHeadOid) ||
        (amendBaseline !== null && amendBaseline.headOid !== normalizedNextHeadOid);
      knownHeadOid = normalizedNextHeadOid;
      hasKnownHeadOid = true;
      slotUpdated = true;
      if (headChangedWhileAway) {
        handleAmendHeadDrift(prevSlotHeadOid, normalizedNextHeadOid);
        return;
      }
    }
    if (slotUpdated) {
      persistCurrentSlot();
    }
  }

  /** 暂存区 indexVersion 变化时立即使旧版 AI 流式预览失效并取消进行中的底层请求（不阻塞暂存，不触碰用户草稿） */
  function onIndexVersionChanged(newIndexVersion: number): void {
    if (!isFiniteNumber(newIndexVersion)) {
      return;
    }
    knownIndexVersion = newIndexVersion;

    if (activeStream !== null && activeStream.indexVersion !== newIndexVersion) {
      invalidateExistingPreview('index_changed');
    }
    persistCurrentSlot();
  }

  /** HEAD/base OID 漂移时立即中止旧 AI 流并作废旧预览，并在 Amend 模式下失效旧基准、保留用户编辑并要求显式确认新目标（P1-14 / R1-P1-01） */
  function onHeadOidChanged(newHeadOid: string | null): void {
    const normalizedNext = normalizeOid(newHeadOid);
    const prevKnown = knownHeadOid;
    const wasKnown = hasKnownHeadOid;
    const headActuallyChanged =
      (wasKnown && prevKnown !== normalizedNext) ||
      (amendBaseline !== null && amendBaseline.headOid !== normalizedNext);
    knownHeadOid = normalizedNext;
    hasKnownHeadOid = true;

    if (headActuallyChanged) {
      handleAmendHeadDrift(prevKnown, normalizedNext);
    }

    if (activeStream !== null) {
      if (activeStreamHasHeadOid && activeStreamHeadOid !== normalizedNext) {
        invalidateExistingPreview('head_changed');
      } else if (
        activeStreamHasBaseOid &&
        !isBaseOidMatchingCurrentContext(activeStreamBaseOid)
      ) {
        invalidateExistingPreview('head_changed');
      } else if (!activeStreamHasBaseOid && headActuallyChanged) {
        invalidateExistingPreview('head_changed');
      }
    }
    persistCurrentSlot();
  }

  /** 按外部 RepoSnapshot 同步仓库归属、indexVersion、HEAD OID 与操作/冲突元数据（触发切仓、暂存变更或 HEAD 漂移取消保护） */
  function syncRepoSnapshot(nextSnapshot: RepoSnapshot | null): void {
    if (nextSnapshot === null) {
      resetForRepoSwitch(null);
      return;
    }
    if (repoId !== nextSnapshot.repoId) {
      resetForRepoSwitch(
        nextSnapshot.repoId,
        nextSnapshot.indexVersion,
        nextSnapshot.headOid,
      );
      syncRepoMetadata(nextSnapshot);
      return;
    }
    if (knownIndexVersion === null) {
      knownIndexVersion = nextSnapshot.indexVersion;
      persistCurrentSlot();
    } else if (knownIndexVersion !== nextSnapshot.indexVersion) {
      onIndexVersionChanged(nextSnapshot.indexVersion);
    }
    syncRepoMetadata(nextSnapshot);
    onHeadOidChanged(nextSnapshot.headOid);
  }

  /** 关闭指定仓库或当前仓库：主动中止并取消所属在途 AI 请求并释放通道（P1-16） */
  async function closeRepo(targetRepoId?: string | null): Promise<void> {
    const closingRepoId = targetRepoId ?? repoId;
    if (closingRepoId === null || closingRepoId.trim().length === 0) {
      return;
    }
    if (repoId === closingRepoId) {
      const pendingRequestId = activeStream?.requestId ?? null;
      resetForRepoSwitch(null);
      if (pendingRequestId !== null) {
        const inFlight = inFlightBackendCancelPromises.get(pendingRequestId);
        if (inFlight !== undefined) {
          await inFlight;
        }
      }
    }
  }

  /** 组件销毁或 Store 退场清理：主动取消并释放所有在途 AI 请求、宽限定时器与 Channel（P1-16 / 10I P0-09 / R2-NEW-P1-02） */
  async function dispose(): Promise<void> {
    if (disposed) {
      return;
    }
    disposed = true;
    amendBaselineRequestSeq += 1;
    amendRiskReverifySeq += 1;
    amendBaselineLoading = false;
    for (const session of trackedSessions.values()) {
      clearSessionTerminalGraceTimer(session);
    }
    const pendingRequestId = activeStream?.requestId ?? null;
    if (streamPhase === 'streaming') {
      terminateActiveStream('disposed');
    } else if (activeStream !== null || streamPhase !== 'idle') {
      invalidateExistingPreview('disposed');
    }
    clearPreviewState();
    if (pendingRequestId !== null) {
      const inFlight = inFlightBackendCancelPromises.get(pendingRequestId);
      if (inFlight !== undefined) {
        await inFlight;
      }
    }
    for (const [reqId] of [...trackedSessions.entries()]) {
      releaseTrackedSession(reqId, true);
    }
    trackedSessions.clear();
  }

  /** 完整重置全部仓库草稿槽、请求历史、宽限定时器与流式预览状态 */
  function reset(): void {
    disposed = false;
    repoSwitchGeneration += 1;
    streamSessionGeneration += 1;
    amendBaselineRequestSeq += 1;
    amendRiskReverifySeq += 1;
    amendBaselineLoading = false;
    lastAmendBaselineLoaders.clear();
    for (const session of trackedSessions.values()) {
      clearSessionTerminalGraceTimer(session);
    }
    if (streamPhase === 'streaming') {
      terminateActiveStream('reset');
    }
    for (const [reqId] of [...trackedSessions.entries()]) {
      releaseTrackedSession(reqId, true);
    }
    trackedSessions.clear();
    clearPreviewState();
    confirmedAiConfigBinding = null;
    repoSlots.clear();
    seenRequestIds.clear();
    requestTerminals.clear();
    requestDispatchStates.clear();
    inFlightBackendCancelPromises.clear();
    succeededCancelRequestIds.clear();
    cancelStatuses.clear();
    cancelLifecycles.clear();
    failedCancelTransports.clear();
    lastTerminalRecord = null;
    lastCancelError = null;
    lastCancelErrorRequestId = null;
    lastCancelRecord = null;
    lastCancelLifecycle = null;
    cancelLifecycleVersion = 0;
    discardPreview = false;
    activeDispatchState = null;
    repoId = null;
    submitting = false;
    refreshInFlight = false;
    activeCommitOperationId = null;
    lastHookEventSeq = 0;
    loadSlotIntoState(createEmptyRepoSlot());
  }

  return {
    get repoId() {
      return repoId;
    },
    get activeRepoId() {
      return repoId;
    },
    get windowId() {
      return windowId;
    },
    get repoGeneration() {
      return repoSwitchGeneration;
    },
    get subject() {
      return subject;
    },
    get body() {
      return body;
    },
    get draftRevision() {
      return draftRevision;
    },
    get noVerify() {
      return noVerify;
    },
    get amend() {
      return amend;
    },
    get amendBaseline(): AmendBaselineState | null {
      return amendBaseline;
    },
    get amendBaselineLoading() {
      return amendBaselineLoading;
    },
    get amendBaselineError() {
      return amendBaselineError;
    },
    get amendDraftModifiedFields(): Readonly<AmendDraftModifiedFields> {
      return { ...amendDraftModifiedFields };
    },
    get amendTargetConfirmationRequired() {
      return amendTargetConfirmationRequired;
    },
    get amendDriftedFromHeadOid() {
      return amendDriftedFromHeadOid;
    },
    get isAmendBaselineReady() {
      return isAmendBaselineReady;
    },
    get amendNotReadyReason() {
      return amendNotReadyReason;
    },
    get canAmendMessageOnlyNow() {
      return canAmendMessageOnlyNow;
    },
    get preAmendDraft(): Readonly<PreAmendDraftBackup> | null {
      return preAmendDraft === null ? null : { ...preAmendDraft };
    },
    get canAmendCurrentRepo() {
      return canAmendCurrentRepo;
    },
    get amendDisabledReason() {
      return amendDisabledReason;
    },
    get effectiveAiBaseOid() {
      return effectiveAiBaseOid;
    },
    get commitMode() {
      return commitMode;
    },
    get submitting() {
      return submitting;
    },
    get activeCommitOperationId() {
      return activeCommitOperationId;
    },
    get refreshInFlight() {
      return refreshInFlight;
    },
    get hookLogs(): readonly string[] {
      return hookLogs;
    },
    get lastError() {
      return lastError;
    },
    get lastCommitError() {
      return lastError;
    },
    get lastErrorStderr() {
      return lastErrorStderr;
    },
    get knownHeadOid() {
      return knownHeadOid;
    },
    get requiresRefreshReview() {
      return requiresRefreshReview;
    },
    get pendingLatestVersions() {
      return pendingLatestVersions;
    },
    get refreshedSnapshot() {
      return refreshedSnapshot;
    },
    get snapshotAppliedForReview() {
      return snapshotAppliedForReview;
    },
    get minRequiredStateVersion() {
      return minRequiredStateVersion;
    },
    get minRequiredIndexVersion() {
      return minRequiredIndexVersion;
    },
    get subjectLength() {
      return subjectLength;
    },
    get subjectOverLimit() {
      return subjectOverLimit;
    },
    get bodyMaxLineLength() {
      return bodyMaxLineLength;
    },
    get bodyOverLimit() {
      return bodyOverLimit;
    },
    get streamPhase() {
      return streamPhase;
    },
    get isGenerating() {
      return isGenerating;
    },
    get aiUiState() {
      return aiUiState;
    },
    get activeStream() {
      return activeStream;
    },
    get activeStreamMeta() {
      return activeStreamMeta;
    },
    get activeRequest() {
      return activeRequest;
    },
    get activeStreamCommitMode() {
      return activeStreamCommitMode;
    },
    get activeStreamBaseOid() {
      return activeStreamBaseOid;
    },
    get streamBuffer() {
      return streamBuffer;
    },
    get previewSubject() {
      return previewSubject;
    },
    get previewBody() {
      return previewBody;
    },
    get lastSeq() {
      return lastSeq;
    },
    get terminalSeen() {
      return terminalSeen;
    },
    get streamError() {
      return streamError;
    },
    get streamProgressMessage() {
      return streamProgressMessage;
    },
    get preGenerationDraft() {
      return preGenerationDraft;
    },
    get manuallyEditedFields(): Readonly<AiManuallyEditedFields> {
      return manuallyEditedFields;
    },
    get lastTerminalRecord() {
      return lastTerminalRecord;
    },
    get lastCancelError() {
      return lastCancelError;
    },
    get lastCancelErrorRequestId() {
      return lastCancelErrorRequestId;
    },
    get lastCancelRecord() {
      return lastCancelRecord;
    },
    get lastCancelLifecycle() {
      return lastCancelLifecycle;
    },
    get cancelLifecycleVersion() {
      return cancelLifecycleVersion;
    },
    get discardPreview() {
      return discardPreview;
    },
    get activeDispatchState() {
      return activeDispatchState;
    },
    get requestTerminalHistorySize() {
      return requestTerminals.size;
    },
    get pendingBackendCancelCount() {
      return inFlightBackendCancelPromises.size;
    },
    get pendingTerminalGraceTimerCount() {
      let count = 0;
      for (const session of trackedSessions.values()) {
        if (session.terminalGraceTimer !== null) {
          count += 1;
        }
      }
      return count;
    },
    get confirmedAiConfigBinding(): Readonly<AiConfirmedConfigBinding> | null {
      return confirmedAiConfigBinding === null
        ? null
        : { ...confirmedAiConfigBinding };
    },
    get cancelledByManualEdit() {
      return cancelledByManualEdit;
    },
    get previewInvalidated() {
      return previewInvalidated;
    },
    get previewInvalidReason() {
      return previewInvalidReason;
    },
    get streamSessionGeneration() {
      return streamSessionGeneration;
    },
    get canAdoptPreview() {
      return canAdoptPreview;
    },
    setSubject,
    setBody,
    updateDraft,
    setNoVerify,
    setAmend,
    toggleAmend,
    loadAmendBaseline,
    confirmAmendTarget,
    isAmendBaselineReadyFor,
    evaluateAmendAiReadiness,
    syncRepoRefs,
    reverifyAmendPushedRisk,
    clearAmendBaselineError,
    resolveAiBaseOid,
    syncRepoMetadata,
    setWindowId,
    setConfirmedAiConfigBinding,
    issueAiStreamIdentity,
    beginAiStream,
    startAiGeneration,
    regenerateAiCommitMessage,
    createSessionFrameHandler,
    applyStreamFrame,
    cancelAiStream,
    stopAiGeneration,
    retryCancelAiGeneration,
    getRequestTerminal,
    getRequestDispatchState,
    isPreviewDiscarded,
    getCancelStatus,
    getCancelLifecycle,
    subscribeAiLifecycle,
    adoptAiPreview,
    acceptPreview: adoptAiPreview,
    dismissAiPreview,
    replayStreamFrames,
    replayStreamFramesJson,
    appendHookLog,
    clearHookLogs,
    clearError,
    applyRefreshedSnapshot,
    acknowledgeSnapshotRefresh,
    confirmSnapshotRefresh: acknowledgeSnapshotRefresh,
    refreshLatestSnapshot,
    commit,
    cancelActiveCommit,
    switchRepo: resetForRepoSwitch,
    resetForRepoSwitch,
    onIndexVersionChanged,
    onHeadOidChanged,
    syncRepoSnapshot,
    closeRepo,
    dispose,
    reset,
  };
}

export type DraftStore = ReturnType<typeof createDraftStore>;

/** 全局默认提交草稿与流式预览 Store 单例 */
export const draftStore: DraftStore = createDraftStore();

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
    const snap = resolveSnapshot();
    if (snap === undefined) {
      return true;
    }
    if (snap === null) {
      return false;
    }
    const store = resolveStore();
    if (store.amend && !store.evaluateAmendAiReadiness(snap).allowed) {
      return false;
    }
    if (snap.allowedActions.hasStagedChanges) {
      return true;
    }
    return (
      resolveAllowAmendWithoutStaged() &&
      store.amend &&
      snap.headKind !== 'Unborn' &&
      snap.conflictCount === 0 &&
      snap.operationKind === 'None' &&
      store.evaluateAmendAiReadiness(snap).allowed &&
      (store.amendBaseline === null || store.amendBaseline.canAmend)
    );
  }

  function computeDisabledReason(): string | null {
    const store = resolveStore();
    const snap = resolveSnapshot();

    if (store.submitting) {
      return '正在执行 Git 提交，请稍候';
    }
    if (store.amend && store.amendBaselineLoading) {
      return '正在加载 Amend 基准信息，请稍候';
    }
    if (resolveIsBusy()) {
      return '仓库正在执行其他写操作，请稍候';
    }
    if (computeIsRepoMismatch()) {
      return '正在同步当前仓库草稿绑定，请稍候';
    }
    if (snap === null || (snap === undefined && store.repoId === null)) {
      return '请先打开本地仓库后再使用 AI 生成';
    }
    if (!resolveAiConfigured()) {
      const custom = source.getAiUnconfiguredReason?.();
      return custom && custom.trim().length > 0
        ? custom.trim()
        : '尚未配置 AI 接口或 API Key，请先在设置中完成配置';
    }
    if (store.amend) {
      const amendAiReadiness = store.evaluateAmendAiReadiness(snap);
      if (!amendAiReadiness.allowed) {
        return (
          amendAiReadiness.reason ??
          'Amend 基准信息尚未就绪，请先重新加载并确认 Amend 目标后再使用 AI 生成'
        );
      }
    }
    if (snap !== undefined && snap !== null && !computeCanGenerateForMode()) {
      return '当前暂存区没有可生成的变更，请先暂存文件';
    }
    return null;
  }

  function buildActionContext(
    override?: Partial<ActionRuntimeContext>,
    eventTarget?: EventTarget | DomFocusElementLike | null,
  ): ActionRuntimeContext {
    const actions = resolveActions();
    const snap = resolveSnapshot();
    const store = resolveStore();
    const hasRepo =
      snap !== undefined
        ? snap !== null && store.repoId === snap.repoId
        : store.repoId !== null;
    const hasStaged = computeCanGenerateForMode();
    const hasUnstaged = snap
      ? snap.files.some((file) => file.worktreeStatus !== 'Unmodified')
      : false;

    // P1-17：仅在明确未传入焦点覆盖时，优先按真实 DOM 焦点或 actionsStore 焦点计算，绝不硬编码误判为 composer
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
      hasStagedChanges: override?.hasStagedChanges ?? hasStaged,
      hasUnstagedChanges: override?.hasUnstagedChanges ?? hasUnstaged,
      hasActiveOperation:
        override?.hasActiveOperation ??
        (snap !== null && snap !== undefined && snap.operationKind !== 'None'),
      hasUpstream: override?.hasUpstream ?? false,
      isBusy: override?.isBusy ?? (resolveIsBusy() || store.submitting),
    };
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
      if (lastSyncedHeadOid === undefined || normalizeOid(nextHeadOid) !== normalizeOid(lastSyncedHeadOid)) {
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
      const store = resolveStore();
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
          const lifecycle =
            reqId !== null ? store.getCancelLifecycle(reqId) : null;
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
