// Amend 响应式状态、每仓隔离槽位与基准控制器（模式切换与异步同步委托给专用无状态子模块）

import {
  getIpcTransportAdapter,
  isTauriRuntime,
  type AiCommitMode,
  type HeadKind,
  type RepoOperationKind,
  type RepoSnapshot,
} from '$lib/ipc';
import type { RefTreeSnapshot } from '$lib/ipc_m11';
import type { AiStreamCancelReason } from './ai-types';
import { getAmendUnavailableReason } from './amend-baseline';
import {
  confirmAmendTargetAction,
  handleAmendHeadDriftAction,
  handleAmendRepoMetadataSyncedAction,
  setAmendModeAction,
  type AmendModeActionPort,
} from './amend-mode-actions';
import {
  evaluateAmendAiReadinessState,
  evaluateAmendReadinessState,
  matchesCurrentAiBaseOid,
  resolveEffectiveAiBaseOid,
  type AmendAiReadinessEvaluation,
  type AmendReadinessContext,
  type AmendReadinessEvaluation,
} from './amend-readiness';
import {
  fetchAndApplyAmendBaseline,
  reverifyAmendBaselineRiskInBackground,
  syncRepoRefsForAmend,
  type AmendSyncPort,
} from './amend-sync';
import { invokeRepoGetAmendBaseline } from './ipc-adapter';
import type {
  AmendBaselineLoader,
  AmendBaselineState,
  AmendDraftModifiedFields,
  AmendSnapshotCheckTarget,
  AmendToggleResult,
  AppError,
  ConfirmAmendTargetOptions,
  PreAmendDraftBackup,
  SetAmendOptions,
  SyncRepoRefsOptions,
} from './types';

/** 单个仓库在 Amend 领域内维护的隔离状态槽 */
interface AmendRepoSlot {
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
}

function createEmptyAmendRepoSlot(): AmendRepoSlot {
  return {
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
  };
}

/** Amend 控制器与外部草稿/仓库/AI 协调的最小窄接口 */
export interface AmendHostPort {
  readonly defaultAmendBaselineLoader: AmendBaselineLoader | null;
  readonly getRepoId: () => string | null;
  readonly getRepoSwitchGeneration: () => number;
  readonly isDisposed: () => boolean;
  readonly getDraftText: () => { subject: string; body: string };
  readonly getRepoMeta: () => {
    knownHeadOid: string | null;
    hasKnownHeadOid: boolean;
    knownHeadKind: HeadKind | null;
    knownOperationKind: RepoOperationKind;
    knownConflictCount: number;
  };
  readonly setDraftText: (
    subject: string,
    body: string,
    bumpRevisionIfChanged: boolean,
  ) => void;
  readonly hydrateHeadFromBaseline: (
    normalizedHeadOid: string | null,
    hasValidHead: boolean,
  ) => void;
  readonly markHeadKindUnborn: () => void;
  readonly persistAllSlots: () => void;
  readonly invalidateAiPreview: (reason: AiStreamCancelReason) => void;
  readonly notifyHeadOidChanged: (nextHeadOid: string | null) => void;
}

/**
 * 创建每仓隔离的 Amend 响应式状态与基准生命周期控制器。
 * 持有 Amend 响应式信号与每仓槽位，将异步同步与模式转换编排委托给 `amend-sync.ts` 与 `amend-mode-actions.ts`。
 */
export function createAmendController(host: AmendHostPort) {
  const amendSlots = new Map<string, AmendRepoSlot>();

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

  let amendBaselineRequestSeq = 0;
  let amendRiskReverifySeq = 0;
  const lastAmendBaselineLoaders = new Map<string, AmendBaselineLoader>();

  const amendDisabledReason = $derived<string | null>(
    getAmendUnavailableReason({
      hasRepo: host.getRepoId() !== null,
      headKind: host.getRepoMeta().knownHeadKind,
      operationKind: host.getRepoMeta().knownOperationKind,
      conflictCount: host.getRepoMeta().knownConflictCount,
      baseline: amendBaseline,
    }),
  );
  const canAmendCurrentRepo = $derived<boolean>(amendDisabledReason === null);

  function buildReadinessContext(): AmendReadinessContext {
    const meta = host.getRepoMeta();
    return {
      repoId: host.getRepoId(),
      amend,
      amendBaselineLoading,
      amendBaseline,
      amendBaselineError,
      amendBaselineAttempted,
      amendTargetConfirmationRequired,
      amendDisabledReason,
      knownHeadOid: meta.knownHeadOid,
      hasKnownHeadOid: meta.hasKnownHeadOid,
    };
  }

  /** 评估当前 Amend 基准是否就绪 */
  function evaluateAmendReadiness(
    snapshotOverride?: AmendSnapshotCheckTarget | null,
  ): AmendReadinessEvaluation {
    return evaluateAmendReadinessState(buildReadinessContext(), snapshotOverride);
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
  const commitMode = $derived<AiCommitMode>(amend ? 'amend' : 'normal');

  /** 解析当前可用的 Amend 基准加载器（未注入且非 Tauri/IPC 适配器环境时返回 null） */
  function resolveAmendBaselineLoader(
    override?: AmendBaselineLoader,
    useRememberedForRepoId?: string | null,
  ): AmendBaselineLoader | null {
    const remembered =
      useRememberedForRepoId && useRememberedForRepoId.length > 0
        ? lastAmendBaselineLoaders.get(useRememberedForRepoId)
        : undefined;
    return (
      override ??
      remembered ??
      host.defaultAmendBaselineLoader ??
      (isTauriRuntime() || getIpcTransportAdapter() !== null
        ? invokeRepoGetAmendBaseline
        : null)
    );
  }

  /** 供 App.svelte / Composer.svelte 结合实时快照复核当前 Amend 基准是否已就绪 */
  function isAmendBaselineReadyFor(
    snapshotOverride?: AmendSnapshotCheckTarget | null,
  ): boolean {
    return amend ? evaluateAmendReadiness(snapshotOverride).ready : false;
  }

  /** 评估当前 Amend 模式下是否允许发起 AI 生成（R1-P1-01） */
  function evaluateAmendAiReadiness(
    snapshotOverride?: AmendSnapshotCheckTarget | null,
  ): AmendAiReadinessEvaluation {
    return evaluateAmendAiReadinessState(
      buildReadinessContext(),
      resolveAmendBaselineLoader() !== null,
      snapshotOverride,
    );
  }

  /** 解析当前提交模式下 AI 生成应使用的基准 OID */
  function resolveAiBaseOid(fallbackHeadOid?: string | null): string | null {
    const meta = host.getRepoMeta();
    return resolveEffectiveAiBaseOid(
      {
        amend,
        amendBaseline,
        hasKnownHeadOid: meta.hasKnownHeadOid,
        knownHeadOid: meta.knownHeadOid,
      },
      fallbackHeadOid,
    );
  }

  /** 判定指定 baseOid 是否与当前提交模式及实时 HEAD/Amend 基准匹配 */
  function isBaseOidMatchingCurrentContext(candidateBaseOid: string | null): boolean {
    const meta = host.getRepoMeta();
    return matchesCurrentAiBaseOid(
      {
        amend,
        amendBaseline,
        hasKnownHeadOid: meta.hasKnownHeadOid,
        knownHeadOid: meta.knownHeadOid,
      },
      candidateBaseOid,
    );
  }

  const effectiveAiBaseOid = $derived<string | null>(resolveAiBaseOid());

  /** 将当前仓库的 Amend 状态写入对应隔离槽位 */
  function persistCurrentSlot(targetRepoId: string | null = host.getRepoId()): void {
    if (targetRepoId === null) {
      return;
    }
    amendSlots.set(targetRepoId, {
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
    });
  }

  /** 从指定仓库槽加载 Amend 状态（无槽位时加载默认空状态） */
  function loadSlot(targetRepoId: string | null): void {
    const slot =
      targetRepoId === null
        ? createEmptyAmendRepoSlot()
        : (amendSlots.get(targetRepoId) ?? createEmptyAmendRepoSlot());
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
  }

  /** 记录用户在 Amend 模式下对标题/正文各字段的独立手工修改（R1-P1-02） */
  function markFieldsModified(fields: { subject?: boolean; body?: boolean }): void {
    if (!amend) {
      return;
    }
    amendDraftModifiedFields = {
      subject: amendDraftModifiedFields.subject || fields.subject === true,
      body: amendDraftModifiedFields.body || fields.body === true,
    };
  }

  /** 清除最近一次 Amend 基准加载错误提示 */
  function clearAmendBaselineError(): void {
    amendBaselineError = null;
    host.persistAllSlots();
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
      const currentDraft = host.getDraftText();
      const nextSubject =
        options?.preserveEditedDuringLoad === true && prevModified.subject
          ? currentDraft.subject
          : backup.subject;
      const nextBody =
        options?.preserveEditedDuringLoad === true && prevModified.body
          ? currentDraft.body
          : backup.body;
      host.setDraftText(nextSubject, nextBody, true);
    }
    host.persistAllSlots();
  }

  /** 递增 Amend 异步请求代次并清空加载态 */
  function cancelPendingRequests(): void {
    amendBaselineRequestSeq += 1;
    amendRiskReverifySeq += 1;
    amendBaselineLoading = false;
  }

  const syncPort: AmendSyncPort = {
    isDisposed: host.isDisposed,
    getRepoId: host.getRepoId,
    getRepoSwitchGeneration: host.getRepoSwitchGeneration,
    isAmendEnabled: () => amend,
    getAmendBaseline: () => amendBaseline,
    getAmendDraftModifiedFields: () => amendDraftModifiedFields,
    getLatestRepoRefs: () => latestRepoRefs,
    getLastSyncedRefsFingerprint: () => lastSyncedRefsFingerprint,
    getDraftText: host.getDraftText,
    getRepoMeta: host.getRepoMeta,
    nextBaselineRequestSeq: () => (amendBaselineRequestSeq += 1),
    getBaselineRequestSeq: () => amendBaselineRequestSeq,
    nextRiskReverifySeq: () => (amendRiskReverifySeq += 1),
    getRiskReverifySeq: () => amendRiskReverifySeq,
    rememberBaselineLoader: (targetRepoId, loader) => {
      lastAmendBaselineLoaders.set(targetRepoId, loader);
    },
    resolveBaselineLoader: (override, targetRepoId) =>
      resolveAmendBaselineLoader(override, targetRepoId),
    setBaselineLoading: (loading) => {
      amendBaselineLoading = loading;
    },
    setBaselineAttempted: (attempted) => {
      amendBaselineAttempted = attempted;
    },
    setBaselineAndError: (baseline, error) => {
      amendBaseline = baseline;
      amendBaselineError = error;
    },
    setBaselineApplied: (applied) => {
      amendBaselineApplied = applied;
    },
    setTargetConfirmationRequired: (required) => {
      amendTargetConfirmationRequired = required;
    },
    setLatestRepoRefs: (refs, fingerprint) => {
      latestRepoRefs = refs;
      lastSyncedRefsFingerprint = fingerprint;
    },
    hydrateHeadFromBaseline: host.hydrateHeadFromBaseline,
    markHeadKindUnborn: host.markHeadKindUnborn,
    setDraftText: host.setDraftText,
    restorePreAmendOnFailure: restorePreAmendDraftAndResetFields,
    notifyHeadOidChanged: host.notifyHeadOidChanged,
    persistSlots: host.persistAllSlots,
  };

  /** 在已勾选 Amend 状态下显式加载或刷新 Amend 基准信息 */
  function loadAmendBaseline(
    loaderOverride?: AmendBaselineLoader,
  ): Promise<AmendToggleResult> {
    const currentRepoId = host.getRepoId();
    if (
      host.isDisposed() ||
      !amend ||
      currentRepoId === null ||
      currentRepoId.trim().length === 0
    ) {
      return Promise.resolve({
        ok: false,
        amend,
        stale: false,
        baseline: amendBaseline,
        error: null,
      });
    }
    const effectiveLoader = resolveAmendBaselineLoader(loaderOverride, currentRepoId);
    if (effectiveLoader === null) {
      return Promise.resolve({
        ok: false,
        amend: true,
        stale: false,
        baseline: amendBaseline,
        error: null,
      });
    }
    return fetchAndApplyAmendBaseline(syncPort, effectiveLoader, currentRepoId, false, {
      preserveUserDraft: amendTargetConfirmationRequired,
      keepConfirmationRequired: amendTargetConfirmationRequired,
    });
  }

  const modeActionPort: AmendModeActionPort = {
    syncPort,
    isDisposed: host.isDisposed,
    getRepoId: host.getRepoId,
    getDraftText: host.getDraftText,
    getRepoMeta: host.getRepoMeta,
    getAmendState: () => ({
      amend,
      amendBaseline,
      amendBaselineLoading,
      amendBaselineError,
      amendTargetConfirmationRequired,
      amendDriftedFromHeadOid,
    }),
    resolveAmendBaselineLoader,
    cancelPendingRequests,
    bumpBaselineRequestSeqOnly: () => {
      amendBaselineRequestSeq += 1;
    },
    enterAmendMode: (backup) => {
      preAmendDraft = backup;
      amend = true;
      amendBaseline = null;
      amendBaselineError = null;
      amendBaselineApplied = false;
      amendDraftModifiedFields = { subject: false, body: false };
      amendTargetConfirmationRequired = false;
      amendDriftedFromHeadOid = null;
    },
    setAmendEnabledRaw: (enabled, loading) => {
      amend = enabled;
      amendBaselineLoading = loading;
    },
    setAmendBaselineError: (error) => {
      amendBaselineError = error;
    },
    clearStaleBaselineIfNotAmend: (nextHeadOid) => {
      if (amendBaseline !== null && amendBaseline.headOid !== nextHeadOid) {
        amendBaseline = null;
        amendBaselineApplied = false;
      }
    },
    markHeadDriftedWhileAmend: (prevHeadOid) => {
      if (amendDriftedFromHeadOid === null) {
        amendDriftedFromHeadOid = amendBaseline?.headOid ?? prevHeadOid;
      }
      amendBaseline = null;
      amendBaselineApplied = false;
      amendBaselineError = null;
      amendTargetConfirmationRequired = true;
    },
    applyConfirmedTarget: (applyBaselineMessage) => {
      if (applyBaselineMessage && amendBaseline !== null) {
        host.setDraftText(amendBaseline.headSubject, amendBaseline.headBody, true);
        amendDraftModifiedFields = { subject: false, body: false };
        amendBaselineApplied = true;
      }
      amendTargetConfirmationRequired = false;
      amendDriftedFromHeadOid = null;
      amendBaselineError = null;
    },
    clearStaleBlockedMetadataError: () => {
      if (amendBaseline !== null && !amendBaseline.canAmend) {
        amendBaseline = null;
      }
      if (amendBaselineError !== null) {
        amendBaselineError = null;
      }
    },
    restorePreAmendDraftAndResetFields,
    loadAmendBaseline,
    invalidateAiPreview: host.invalidateAiPreview,
    persistAllSlots: host.persistAllSlots,
  };

  /** 显式重新核实当前 Amend 基准的远端已推送风险（R1-P2-05） */
  function reverifyAmendPushedRisk(
    options?: SyncRepoRefsOptions,
  ): Promise<AmendToggleResult | null> {
    const currentRepoId = host.getRepoId();
    if (
      host.isDisposed() ||
      !amend ||
      amendBaseline === null ||
      currentRepoId === null ||
      amendBaseline.repoId !== currentRepoId
    ) {
      return Promise.resolve(null);
    }
    const effectiveLoader = resolveAmendBaselineLoader(
      options?.baselineLoader,
      currentRepoId,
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
      syncPort,
      effectiveLoader,
      currentRepoId,
      amendBaseline.headOid,
    );
  }

  /** 提交成功后彻底复位当前仓库的 Amend 模式、基准与备份状态 */
  function resetAfterCommitSuccess(): void {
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
  }

  /** 完整清空全部仓库的 Amend 槽位与记忆加载器 */
  function resetAll(): void {
    cancelPendingRequests();
    lastAmendBaselineLoaders.clear();
    amendSlots.clear();
    loadSlot(null);
  }

  return {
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
    evaluateAmendReadiness,
    isAmendBaselineReadyFor,
    evaluateAmendAiReadiness,
    resolveAiBaseOid,
    isBaseOidMatchingCurrentContext,
    persistCurrentSlot,
    loadSlot,
    markFieldsModified,
    clearAmendBaselineError,
    handleHeadDrift: (prevHeadOid: string | null, nextHeadOid: string | null) =>
      handleAmendHeadDriftAction(modeActionPort, prevHeadOid, nextHeadOid),
    confirmAmendTarget: (options?: ConfirmAmendTargetOptions) =>
      confirmAmendTargetAction(modeActionPort, options),
    setAmend: (value: boolean, options?: SetAmendOptions) =>
      setAmendModeAction(modeActionPort, value, options),
    toggleAmend: (options?: SetAmendOptions) =>
      setAmendModeAction(modeActionPort, !amend, options),
    loadAmendBaseline,
    syncRepoRefs: (refs: RefTreeSnapshot | null, options?: SyncRepoRefsOptions) =>
      syncRepoRefsForAmend(syncPort, refs, options),
    reverifyAmendPushedRisk,
    handleRepoMetadataSynced: (snapshot: RepoSnapshot, metadataChanged: boolean) =>
      handleAmendRepoMetadataSyncedAction(modeActionPort, snapshot, metadataChanged),
    cancelPendingRequests,
    resetAfterCommitSuccess,
    resetAll,
  };
}

export type AmendController = ReturnType<typeof createAmendController>;
