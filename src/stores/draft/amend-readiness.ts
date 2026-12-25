// Amend 基准就绪门控、AI 基准 OID 解析与自定义跟踪引用已推送风险合并（纯函数）

import type { HeadKind, RepoOperationKind } from '$lib/ipc';
import type { RefTreeSnapshot } from '$lib/ipc_m11';
import {
  applyPushedRiskToAmendBaseline,
  evaluateAmendPushedRiskFromRefs,
  getAmendUnavailableReason,
} from './amend-baseline';
import { normalizeOid } from './primitives';
import type {
  AmendBaselineState,
  AmendSnapshotCheckTarget,
  AppError,
} from './types';

/** 评估 Amend 就绪态所需的只读状态快照 */
export interface AmendReadinessContext {
  repoId: string | null;
  amend: boolean;
  amendBaselineLoading: boolean;
  amendBaseline: AmendBaselineState | null;
  amendBaselineError: AppError | null;
  amendBaselineAttempted: boolean;
  amendTargetConfirmationRequired: boolean;
  amendDisabledReason: string | null;
  knownHeadOid: string | null;
  hasKnownHeadOid: boolean;
}

/** Amend 基准就绪校验结果 */
export interface AmendReadinessEvaluation {
  ready: boolean;
  reason: string | null;
}

/** Amend 模式下 AI 生成准入校验结果 */
export interface AmendAiReadinessEvaluation {
  allowed: boolean;
  reason: string | null;
}

/**
 * 评估当前 Amend 基准是否已加载、与仓库/HEAD 完全匹配且已通过 HEAD 漂移目标确认（R1-P1-01）：
 * - 非 Amend 模式下返回 `{ ready: true, reason: null }`；
 * - Amend 模式下严禁接受空基准、错仓基准、旧 HEAD 基准或未经确认的漂移目标。
 */
export function evaluateAmendReadinessState(
  ctx: AmendReadinessContext,
  snapshotOverride?: AmendSnapshotCheckTarget | null,
): AmendReadinessEvaluation {
  if (!ctx.amend) {
    return { ready: true, reason: null };
  }
  if (ctx.amendBaselineLoading) {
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
    if (ctx.repoId === null || snapshotOverride.repoId !== ctx.repoId) {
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
      baseline: ctx.amendBaseline,
    });
    if (snapUnavailable !== null) {
      return { ready: false, reason: snapUnavailable };
    }
  } else if (ctx.amendDisabledReason !== null) {
    return { ready: false, reason: ctx.amendDisabledReason };
  }

  const expectedHead =
    snapshotOverride !== undefined && snapshotOverride !== null
      ? normalizeOid(snapshotOverride.headOid)
      : ctx.hasKnownHeadOid
        ? ctx.knownHeadOid
        : undefined;

  if (ctx.amendTargetConfirmationRequired) {
    if (
      ctx.amendBaseline === null ||
      ctx.repoId === null ||
      ctx.amendBaseline.repoId !== ctx.repoId ||
      (expectedHead !== undefined &&
        (expectedHead === null || ctx.amendBaseline.headOid !== expectedHead))
    ) {
      return {
        ready: false,
        reason: '仓库 HEAD 已发生变化，请先重新加载新 HEAD 基准并确认 Amend 目标后再继续',
      };
    }
    return {
      ready: false,
      reason:
        '仓库 HEAD 已发生变化，请先确认是否以新 HEAD 作为 Amend 目标（或取消 Amend）后再继续',
    };
  }

  if (ctx.amendBaseline === null) {
    return {
      ready: false,
      reason: 'Amend 基准信息尚未加载完成，请先重新加载当前 HEAD 基准后再执行 Amend',
    };
  }
  if (ctx.repoId === null || ctx.amendBaseline.repoId !== ctx.repoId) {
    return {
      ready: false,
      reason: 'Amend 基准所属仓库与当前仓库不匹配，请重新加载基准后再执行 Amend',
    };
  }
  if (!ctx.amendBaseline.hasHead || !ctx.amendBaseline.canAmend) {
    return {
      ready: false,
      reason: '当前仓库状态不允许执行 Amend（存在进行中操作或未解决冲突）',
    };
  }
  if (
    expectedHead !== undefined &&
    (expectedHead === null || ctx.amendBaseline.headOid !== expectedHead)
  ) {
    return {
      ready: false,
      reason: 'Amend 基准与当前仓库 HEAD 不匹配，请先重新加载并确认新目标后再执行 Amend',
    };
  }
  return { ready: true, reason: null };
}

/**
 * 评估当前 Amend 模式下是否允许发起 AI 生成（R1-P1-01）：
 * - 生产与全部已知 HEAD / 存在基准加载器 / 发生过漂移的场景均严格要求基准就绪；
 * - 仅在无头且未注入加载器、未绑定 HEAD、无漂移与无错误的纯兼容单测模式下保留既有无加载器回退。
 */
export function evaluateAmendAiReadinessState(
  ctx: AmendReadinessContext,
  hasBaselineLoader: boolean,
  snapshotOverride?: AmendSnapshotCheckTarget | null,
): AmendAiReadinessEvaluation {
  if (!ctx.amend) {
    return { allowed: true, reason: null };
  }
  const readiness = evaluateAmendReadinessState(ctx, snapshotOverride);
  if (readiness.ready) {
    return { allowed: true, reason: null };
  }
  const isLegacyHeadlessNoLoader =
    !ctx.amendBaselineLoading &&
    ctx.amendBaseline === null &&
    ctx.amendBaselineError === null &&
    !ctx.amendBaselineAttempted &&
    !ctx.amendTargetConfirmationRequired &&
    !ctx.hasKnownHeadOid &&
    !hasBaselineLoader &&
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
export function resolveEffectiveAiBaseOid(
  params: {
    amend: boolean;
    amendBaseline: AmendBaselineState | null;
    hasKnownHeadOid: boolean;
    knownHeadOid: string | null;
  },
  fallbackHeadOid?: string | null,
): string | null {
  const fallbackNormalized =
    fallbackHeadOid !== undefined
      ? normalizeOid(fallbackHeadOid)
      : params.hasKnownHeadOid
        ? params.knownHeadOid
        : null;
  if (params.amend && params.amendBaseline !== null && params.amendBaseline.hasHead) {
    if (
      !params.hasKnownHeadOid ||
      params.knownHeadOid === null ||
      params.amendBaseline.headOid === params.knownHeadOid
    ) {
      return params.amendBaseline.aiDiffParentOid;
    }
  }
  return fallbackNormalized;
}

/** 判定指定 baseOid 是否与当前提交模式及实时 HEAD/Amend 基准匹配 */
export function matchesCurrentAiBaseOid(
  params: {
    amend: boolean;
    amendBaseline: AmendBaselineState | null;
    hasKnownHeadOid: boolean;
    knownHeadOid: string | null;
  },
  candidateBaseOid: string | null,
): boolean {
  if (params.amend && params.amendBaseline !== null && params.amendBaseline.hasHead) {
    if (candidateBaseOid === params.amendBaseline.aiDiffParentOid) {
      return (
        !params.hasKnownHeadOid ||
        params.knownHeadOid === null ||
        params.amendBaseline.headOid === params.knownHeadOid
      );
    }
    // 与后端 lib.rs 保持一致：Amend 模式下亦兼容直接传入待修订 HEAD OID 的既有调用方
    if (params.hasKnownHeadOid && candidateBaseOid === params.knownHeadOid) {
      return true;
    }
    return false;
  }
  return !params.hasKnownHeadOid || candidateBaseOid === params.knownHeadOid;
}

/** 将前端已知的自定义跟踪引用映射已推送判定合并到后端返回的 AmendBaselineState（R1-P2-05） */
export function reconcileAmendBaselineWithRefs(
  derived: AmendBaselineState,
  latestRepoRefs: RefTreeSnapshot | null,
  targetRepoId: string,
): AmendBaselineState {
  if (latestRepoRefs === null || latestRepoRefs.repoId !== targetRepoId) {
    return derived;
  }
  const refsEval = evaluateAmendPushedRiskFromRefs(latestRepoRefs, derived.headOid);
  if (refsEval.determined && refsEval.usedCustomTrackingRef) {
    return applyPushedRiskToAmendBaseline(
      derived,
      refsEval.isPushedToUpstream,
      refsEval.upstreamRef,
    );
  }
  return derived;
}

/** 判定仓库元数据是否已恢复到可安全启用 Amend 的干净态 */
export function isRepoMetadataCleanForAmend(meta: {
  knownHeadKind: HeadKind | null;
  knownOperationKind: RepoOperationKind;
  knownConflictCount: number;
}): boolean {
  return (
    meta.knownHeadKind !== 'Unborn' &&
    meta.knownOperationKind === 'None' &&
    meta.knownConflictCount === 0
  );
}
