// Amend 基准异步拉取（三重竞态护栏）、后台已推送风险重验与引用树同步

import type { HeadKind, RepoOperationKind } from '$lib/ipc';
import type { RefTreeSnapshot } from '$lib/ipc_m11';
import { normalizeAndSanitizeError } from './ai-redaction';
import {
  applyPushedRiskToAmendBaseline,
  computeRepoRefsFingerprint,
  deriveAmendBaselineState,
  evaluateAmendPushedRiskFromRefs,
  getAmendUnavailableReason,
} from './amend-baseline';
import { reconcileAmendBaselineWithRefs } from './amend-readiness';
import { normalizeOid } from './primitives';
import type {
  AmendBaselineLoader,
  AmendBaselineState,
  AmendDraftModifiedFields,
  AmendToggleResult,
  AppError,
  SyncRepoRefsOptions,
} from './types';

/** Amend 异步同步流程所需的最小状态端口（仅限 Amend 自身与只读仓库上下文） */
export interface AmendSyncPort {
  readonly isDisposed: () => boolean;
  readonly getRepoId: () => string | null;
  readonly getRepoSwitchGeneration: () => number;
  readonly isAmendEnabled: () => boolean;
  readonly getAmendBaseline: () => AmendBaselineState | null;
  readonly getAmendDraftModifiedFields: () => AmendDraftModifiedFields;
  readonly getLatestRepoRefs: () => RefTreeSnapshot | null;
  readonly getLastSyncedRefsFingerprint: () => string | null;
  readonly getDraftText: () => { subject: string; body: string };
  readonly getRepoMeta: () => {
    knownHeadOid: string | null;
    hasKnownHeadOid: boolean;
    knownHeadKind: HeadKind | null;
    knownOperationKind: RepoOperationKind;
    knownConflictCount: number;
  };
  readonly nextBaselineRequestSeq: () => number;
  readonly getBaselineRequestSeq: () => number;
  readonly nextRiskReverifySeq: () => number;
  readonly getRiskReverifySeq: () => number;
  readonly rememberBaselineLoader: (repoId: string, loader: AmendBaselineLoader) => void;
  readonly resolveBaselineLoader: (
    override?: AmendBaselineLoader,
    targetRepoId?: string | null,
  ) => AmendBaselineLoader | null;
  readonly setBaselineLoading: (loading: boolean) => void;
  readonly setBaselineAttempted: (attempted: boolean) => void;
  readonly setBaselineAndError: (
    baseline: AmendBaselineState | null,
    error: AppError | null,
  ) => void;
  readonly setBaselineApplied: (applied: boolean) => void;
  readonly setTargetConfirmationRequired: (required: boolean) => void;
  readonly setLatestRepoRefs: (
    refs: RefTreeSnapshot | null,
    fingerprint: string | null,
  ) => void;
  readonly hydrateHeadFromBaseline: (
    normalizedHeadOid: string | null,
    hasValidHead: boolean,
  ) => void;
  readonly markHeadKindUnborn: () => void;
  readonly setDraftText: (
    subject: string,
    body: string,
    bumpRevisionIfChanged: boolean,
  ) => void;
  readonly restorePreAmendOnFailure: (options: {
    preserveBaseline: AmendBaselineState | null;
    preserveError: AppError | null;
    preserveEditedDuringLoad: boolean;
  }) => void;
  readonly notifyHeadOidChanged: (nextHeadOid: string | null) => void;
  readonly persistSlots: () => void;
}

/**
 * 异步拉取当前仓库的 Amend 基准信息（带单调请求序号、切仓代际及 `(repoId, headOid)` 三重竞态保护）：
 * - 迟到响应在取消 Amend、切换仓库、HEAD 漂移或被更新请求取代后一律静默丢弃（`stale: true`）；
 * - 成功且 `hasHead && canAmend` 时，按字段独立判断（R1-P1-02）：仅对加载期间未被用户手改的字段执行回填；
 * - 若处于 HEAD 漂移后的目标重新加载（`preserveUserDraft: true`），保留用户已有编辑并保持待确认门控；
 * - 遇到 Unborn HEAD、`!canAmend` 或 IPC 失败时，退出 Amend 并保留用户在加载期间的新编辑，同时保留脱敏错误。
 */
export async function fetchAndApplyAmendBaseline(
  port: AmendSyncPort,
  loader: AmendBaselineLoader,
  targetRepoId: string,
  revertOnFailure: boolean,
  fetchOptions?: {
    preserveUserDraft?: boolean;
    keepConfirmationRequired?: boolean;
  },
): Promise<AmendToggleResult> {
  const capturedReqSeq = port.nextBaselineRequestSeq();
  port.nextRiskReverifySeq();
  const capturedRepoGen = port.getRepoSwitchGeneration();
  const initialMeta = port.getRepoMeta();
  const capturedHasHeadOid = initialMeta.hasKnownHeadOid;
  const capturedHeadOid = initialMeta.knownHeadOid;

  port.setBaselineAttempted(true);
  port.rememberBaselineLoader(targetRepoId, loader);
  port.setBaselineLoading(true);
  port.setBaselineAndError(port.getAmendBaseline(), null);
  port.persistSlots();

  try {
    const response = await loader({ repoId: targetRepoId });

    // 三重竞态护栏：序号、切仓/仓库归属、仍处于 Amend 模式，以及响应归属与 HEAD OID 一致性
    if (
      port.isDisposed() ||
      capturedReqSeq !== port.getBaselineRequestSeq() ||
      capturedRepoGen !== port.getRepoSwitchGeneration() ||
      port.getRepoId() !== targetRepoId ||
      !port.isAmendEnabled()
    ) {
      return {
        ok: false,
        amend: port.isAmendEnabled(),
        stale: true,
        baseline: null,
        error: null,
      };
    }

    const currentMeta = port.getRepoMeta();
    const normalizedRespHead = normalizeOid(response.headOid);
    if (
      response.repoId !== targetRepoId ||
      (capturedHasHeadOid &&
        capturedHeadOid !== null &&
        normalizedRespHead !== capturedHeadOid) ||
      (currentMeta.hasKnownHeadOid &&
        currentMeta.knownHeadOid !== null &&
        normalizedRespHead !== currentMeta.knownHeadOid)
    ) {
      port.setBaselineLoading(false);
      return {
        ok: false,
        amend: port.isAmendEnabled(),
        stale: true,
        baseline: null,
        error: null,
      };
    }

    const derived = reconcileAmendBaselineWithRefs(
      deriveAmendBaselineState(response),
      port.getLatestRepoRefs(),
      targetRepoId,
    );
    port.setBaselineLoading(false);
    port.hydrateHeadFromBaseline(normalizedRespHead, derived.hasHead);

    const hydratedMeta = port.getRepoMeta();
    if (!derived.hasHead || !derived.canAmend) {
      const unavailableReason =
        getAmendUnavailableReason({
          hasRepo: true,
          headKind: hydratedMeta.knownHeadKind,
          operationKind: hydratedMeta.knownOperationKind,
          conflictCount: hydratedMeta.knownConflictCount,
          baseline: derived,
        }) ?? '当前仓库状态不允许执行 Amend';
      const unavailableErr: AppError = {
        code: hydratedMeta.knownConflictCount > 0 ? 'RepoConflict' : 'InvalidInput',
        message: unavailableReason,
        retryable: false,
        details: {
          reason: 'amend_not_allowed',
          headOid: derived.headOid,
          canAmendMessageOnly: derived.canAmendMessageOnly,
        },
      };
      if (revertOnFailure) {
        port.restorePreAmendOnFailure({
          preserveBaseline: derived,
          preserveError: unavailableErr,
          preserveEditedDuringLoad: true,
        });
      } else {
        port.setBaselineAndError(derived, unavailableErr);
        port.persistSlots();
      }
      return {
        ok: false,
        amend: port.isAmendEnabled(),
        stale: false,
        baseline: derived,
        error: unavailableErr,
      };
    }

    port.setBaselineAndError(derived, null);

    // 仅在非漂移保稿重载时执行按字段独立回填，杜绝单字段编辑导致旧普通草稿另一字段混入 Amend（R1-P1-02）
    if (fetchOptions?.preserveUserDraft !== true) {
      const modified = port.getAmendDraftModifiedFields();
      const draft = port.getDraftText();
      const nextSubject = modified.subject ? draft.subject : derived.headSubject;
      const nextBody = modified.body ? draft.body : derived.headBody;
      port.setDraftText(nextSubject, nextBody, true);
      port.setBaselineApplied(true);
    }

    if (fetchOptions?.keepConfirmationRequired === true) {
      port.setTargetConfirmationRequired(true);
    }

    port.persistSlots();
    return {
      ok: true,
      amend: true,
      stale: false,
      baseline: derived,
      error: null,
    };
  } catch (err) {
    if (
      port.isDisposed() ||
      capturedReqSeq !== port.getBaselineRequestSeq() ||
      capturedRepoGen !== port.getRepoSwitchGeneration() ||
      port.getRepoId() !== targetRepoId ||
      !port.isAmendEnabled()
    ) {
      return {
        ok: false,
        amend: port.isAmendEnabled(),
        stale: true,
        baseline: null,
        error: null,
      };
    }

    const normalizedErr = normalizeAndSanitizeError(err);
    port.setBaselineLoading(false);

    // 识别后端返回的 Unborn HEAD 不可 Amend 错误，同步标记 knownHeadKind 以便 UI 持久禁用并展示原因
    if (
      normalizedErr.code === 'InvalidInput' &&
      /unborn/i.test(normalizedErr.message)
    ) {
      port.markHeadKindUnborn();
    }

    if (revertOnFailure) {
      port.restorePreAmendOnFailure({
        preserveBaseline: null,
        preserveError: normalizedErr,
        preserveEditedDuringLoad: true,
      });
    } else {
      port.setBaselineAndError(port.getAmendBaseline(), normalizedErr);
      port.persistSlots();
    }

    return {
      ok: false,
      amend: port.isAmendEnabled(),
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
export async function reverifyAmendBaselineRiskInBackground(
  port: AmendSyncPort,
  loader: AmendBaselineLoader,
  targetRepoId: string,
  expectedHeadOid: string,
): Promise<AmendToggleResult | null> {
  const capturedRiskSeq = port.nextRiskReverifySeq();
  const capturedRepoGen = port.getRepoSwitchGeneration();
  port.rememberBaselineLoader(targetRepoId, loader);

  try {
    const response = await loader({ repoId: targetRepoId });
    const currentBaseline = port.getAmendBaseline();
    if (
      port.isDisposed() ||
      capturedRiskSeq !== port.getRiskReverifySeq() ||
      capturedRepoGen !== port.getRepoSwitchGeneration() ||
      port.getRepoId() !== targetRepoId ||
      !port.isAmendEnabled() ||
      currentBaseline === null
    ) {
      return {
        ok: false,
        amend: port.isAmendEnabled(),
        stale: true,
        baseline: null,
        error: null,
      };
    }

    const meta = port.getRepoMeta();
    const normalizedRespHead = normalizeOid(response.headOid);
    if (
      response.repoId !== targetRepoId ||
      normalizedRespHead !== expectedHeadOid ||
      currentBaseline.headOid !== expectedHeadOid ||
      (meta.hasKnownHeadOid &&
        meta.knownHeadOid !== null &&
        meta.knownHeadOid !== expectedHeadOid)
    ) {
      return {
        ok: false,
        amend: port.isAmendEnabled(),
        stale: true,
        baseline: null,
        error: null,
      };
    }

    const derived = reconcileAmendBaselineWithRefs(
      deriveAmendBaselineState(response),
      port.getLatestRepoRefs(),
      targetRepoId,
    );
    const merged: AmendBaselineState = {
      ...currentBaseline,
      stateVersion: derived.stateVersion,
      indexVersion: derived.indexVersion,
      canAmend: derived.canAmend,
      canAmendMessageOnly: derived.canAmendMessageOnly,
      allowMessageOnlyAmend: derived.allowMessageOnlyAmend,
      isPushedToUpstream: derived.isPushedToUpstream,
      upstreamRef: derived.upstreamRef,
      warningMessage: derived.warningMessage,
    };
    port.setBaselineAndError(merged, null);
    port.persistSlots();
    return {
      ok: true,
      amend: true,
      stale: false,
      baseline: merged,
      error: null,
    };
  } catch {
    return null;
  }
}

/**
 * 同步仓库引用树快照（R1-P2-05）：
 * - 若检测到 HEAD OID 漂移，立即触发 HEAD 漂移保护；
 * - 若 HEAD OID 未变但远端引用、跟踪引用或领先/落后状态变化，即时依据 `refs` 重算风险并按需后台重验。
 */
export function syncRepoRefsForAmend(
  port: AmendSyncPort,
  refs: RefTreeSnapshot | null,
  options?: SyncRepoRefsOptions,
): Promise<AmendToggleResult | null> {
  const currentRepoId = port.getRepoId();
  if (port.isDisposed() || refs === null || currentRepoId === null || refs.repoId !== currentRepoId) {
    return Promise.resolve(null);
  }

  const meta = port.getRepoMeta();
  const nextRefsHead = normalizeOid(refs.headOid);
  const nextFingerprint = computeRepoRefsFingerprint(refs);
  if (meta.hasKnownHeadOid && nextRefsHead !== meta.knownHeadOid) {
    port.setLatestRepoRefs(refs, nextFingerprint);
    port.notifyHeadOidChanged(nextRefsHead);
    return Promise.resolve(null);
  }

  const refsChanged = nextFingerprint !== port.getLastSyncedRefsFingerprint();
  port.setLatestRepoRefs(refs, nextFingerprint);

  if (!refsChanged && options?.forceReverify !== true) {
    port.persistSlots();
    return Promise.resolve(null);
  }

  const baseline = port.getAmendBaseline();
  if (!port.isAmendEnabled() || baseline === null || baseline.repoId !== currentRepoId) {
    port.persistSlots();
    return Promise.resolve(null);
  }

  const riskEval = evaluateAmendPushedRiskFromRefs(refs, baseline.headOid);
  let activeBaseline = baseline;
  if (riskEval.determined) {
    activeBaseline = applyPushedRiskToAmendBaseline(
      baseline,
      riskEval.isPushedToUpstream,
      riskEval.upstreamRef,
    );
    port.setBaselineAndError(activeBaseline, null);
    port.persistSlots();
    // 自定义跟踪引用映射（非 refs/remotes/）由前端 refs 权威判定，避免被仅认 refs/remotes/ 的后端覆盖回 false
    if (riskEval.usedCustomTrackingRef) {
      return Promise.resolve({
        ok: true,
        amend: true,
        stale: false,
        baseline: activeBaseline,
        error: null,
      });
    }
  } else {
    port.persistSlots();
  }

  const effectiveLoader = port.resolveBaselineLoader(
    options?.baselineLoader,
    currentRepoId,
  );
  if (effectiveLoader === null) {
    return Promise.resolve({
      ok: true,
      amend: true,
      stale: false,
      baseline: activeBaseline,
      error: null,
    });
  }

  return reverifyAmendBaselineRiskInBackground(
    port,
    effectiveLoader,
    currentRepoId,
    activeBaseline.headOid,
  );
}
