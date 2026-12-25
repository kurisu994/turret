// Amend 基准状态派生、上游已推送风险判定与不可用原因

import type { HeadKind, RepoOperationKind } from '$lib/ipc';
import type { AmendBaselineResponse, RefTreeSnapshot } from '$lib/ipc_m11';
import { normalizeOid } from './primitives';
import type {
  AmendBaselineState,
  AmendPushedRiskEvaluation,
} from './types';

/** 将远端上游全引用名（如 `refs/remotes/origin/main`）格式化为简洁可读名称 */
export function formatUpstreamRefLabel(upstreamRef: string | null): string | null {
  if (upstreamRef === null) {
    return null;
  }
  const trimmed = upstreamRef.trim();
  if (trimmed.length === 0) {
    return null;
  }
  if (trimmed.startsWith('refs/remotes/')) {
    return trimmed.slice('refs/remotes/'.length);
  }
  return trimmed;
}

/** 根据已推送标记与上游引用名生成统一的客观风险提示文案（仅提示不阻断） */
export function buildAmendPushedWarningMessage(
  isPushedToUpstream: boolean,
  upstreamRef: string | null,
): string | null {
  if (!isPushedToUpstream) {
    return null;
  }
  const upstreamLabel = formatUpstreamRefLabel(upstreamRef);
  return upstreamLabel !== null
    ? `当前 HEAD 提交已推送至上游分支（${upstreamLabel}）。Amend 将改写提交历史并生成新 SHA，后续推送可能需要安全强推（Force Push with Lease）；此提示不会阻断您继续 Amend。`
    : '当前 HEAD 提交已推送至上游远端分支。Amend 将改写提交历史并生成新 SHA，后续推送可能需要安全强推（Force Push with Lease）；此提示不会阻断您继续 Amend。';
}

/** 基于最新已推送状态与上游引用构造更新后的 AmendBaselineState 不可变副本 */
/** 基于最新已推送状态与上游引用构造更新后的 AmendBaselineState 不可变副本 */
export function applyPushedRiskToAmendBaseline(
  baseline: AmendBaselineState,
  isPushedToUpstream: boolean,
  upstreamRef: string | null,
): AmendBaselineState {
  const warningMessage = buildAmendPushedWarningMessage(
    isPushedToUpstream,
    upstreamRef,
  );
  if (
    baseline.isPushedToUpstream === isPushedToUpstream &&
    baseline.upstreamRef === upstreamRef &&
    baseline.warningMessage === warningMessage
  ) {
    return baseline;
  }
  return {
    ...baseline,
    isPushedToUpstream,
    upstreamRef,
    warningMessage,
  };
}

/** 计算 RefTreeSnapshot 的确定性指纹，用于检测 HEAD 不变时的远端/跟踪引用变动（R1-P2-05） */
/** 计算 RefTreeSnapshot 的确定性指纹，用于检测 HEAD 不变时的远端/跟踪引用变动 */
export function computeRepoRefsFingerprint(refs: RefTreeSnapshot): string {
  const localSig = refs.localBranches
    .map((branch) => ({
      fullName: branch.fullName,
      targetOid: normalizeOid(branch.targetOid) ?? '',
      isHead: branch.isHead,
      upstreamFullName: branch.upstreamFullName ?? null,
      ahead: branch.aheadBehind?.ahead ?? null,
      behind: branch.aheadBehind?.behind ?? null,
      diverged: branch.aheadBehind?.diverged ?? null,
    }))
    .sort((a, b) => a.fullName.localeCompare(b.fullName));
  const remoteSig = refs.remoteBranches
    .map((remote) => ({
      fullName: remote.fullName,
      targetOid: normalizeOid(remote.targetOid) ?? '',
      remoteName: remote.remoteName ?? null,
    }))
    .sort((a, b) => a.fullName.localeCompare(b.fullName));
  return JSON.stringify({
    repoId: refs.repoId,
    headRef: refs.headRef ?? null,
    headOid: normalizeOid(refs.headOid),
    localBranches: localSig,
    remoteBranches: remoteSig,
  });
}

/**
 * 基于前端已持有的 RefTreeSnapshot 重新核实指定 HEAD 提交的远端已推送风险（R1-P2-05）：
 * - 排除 `refs/heads/...` 本地跟踪分支（与后端 `remote=.` 边界保持一致）；
 * - 同时支持标准 `refs/remotes/...` 与自定义跟踪引用命名空间（如 `refs/tracked/...`、`refs/custom-remotes/...`）；
 * - 通过远端引用 OID 精确命中或 `aheadBehind.ahead === 0` 准确判断 HEAD 是否已被远端包含。
 */
export function evaluateAmendPushedRiskFromRefs(
  refs: RefTreeSnapshot,
  headOid: string,
): AmendPushedRiskEvaluation {
  const normalizedHeadOid = normalizeOid(headOid);
  if (normalizedHeadOid === null) {
    return {
      determined: false,
      isPushedToUpstream: false,
      upstreamRef: null,
      usedCustomTrackingRef: false,
    };
  }

  const refsHeadOid = normalizeOid(refs.headOid);
  if (refsHeadOid !== null && refsHeadOid !== normalizedHeadOid) {
    return {
      determined: false,
      isPushedToUpstream: false,
      upstreamRef: null,
      usedCustomTrackingRef: false,
    };
  }

  const headBranch =
    refs.localBranches.find((branch) => branch.isHead) ??
    (refs.headRef !== null
      ? refs.localBranches.find((branch) => branch.fullName === refs.headRef)
      : undefined);

  if (headBranch === undefined) {
    // 分离头指针（Detached HEAD）不绑定分支上游
    return {
      determined: true,
      isPushedToUpstream: false,
      upstreamRef: null,
      usedCustomTrackingRef: false,
    };
  }

  if (normalizeOid(headBranch.targetOid) !== normalizedHeadOid) {
    return {
      determined: false,
      isPushedToUpstream: false,
      upstreamRef: null,
      usedCustomTrackingRef: false,
    };
  }

  const rawUpstream = headBranch.upstreamFullName?.trim() ?? '';
  if (rawUpstream.length === 0 || rawUpstream.startsWith('refs/heads/')) {
    return {
      determined: true,
      isPushedToUpstream: false,
      upstreamRef: null,
      usedCustomTrackingRef: false,
    };
  }

  const usedCustomTrackingRef = !rawUpstream.startsWith('refs/remotes/');
  const matchedRemote = refs.remoteBranches.find(
    (remote) => remote.fullName.trim() === rawUpstream,
  );

  if (
    matchedRemote !== undefined &&
    normalizeOid(matchedRemote.targetOid) === normalizedHeadOid
  ) {
    return {
      determined: true,
      isPushedToUpstream: true,
      upstreamRef: rawUpstream,
      usedCustomTrackingRef,
    };
  }

  if (headBranch.aheadBehind !== null) {
    return {
      determined: true,
      isPushedToUpstream: headBranch.aheadBehind.ahead === 0,
      upstreamRef: rawUpstream,
      usedCustomTrackingRef,
    };
  }

  if (matchedRemote !== undefined) {
    // 远端跟踪引用存在但 OID 与 HEAD 不同且缺少 aheadBehind 时，需由后端祖先检查裁定
    return {
      determined: false,
      isPushedToUpstream: false,
      upstreamRef: rawUpstream,
      usedCustomTrackingRef,
    };
  }

  // 上游跟踪引用已失效（[gone]）且无 aheadBehind
  return {
    determined: true,
    isPushedToUpstream: false,
    upstreamRef: null,
    usedCustomTrackingRef,
  };
}

/**
 * 将后端冻结 DTO `AmendBaselineResponse` 确定性映射为前端消费的 `AmendBaselineState`：
 * - 保留全部原始冻结字段，并派生 `parentCount`、`aiDiffParentOid`（首父 HEAD^1 或根提交 null）、
 *   已推送上游风险提示 `warningMessage`（只提示不阻断）及根提交/多父合并提交说明 `commitStructureNote`。
 */
export function deriveAmendBaselineState(
  response: AmendBaselineResponse,
): AmendBaselineState {
  const normalizedHeadOid = normalizeOid(response.headOid) ?? response.headOid.trim();
  const normalizedParents = response.parentOids
    .map((oid) => normalizeOid(oid))
    .filter((oid): oid is string => oid !== null);
  const parentCount = normalizedParents.length;
  const isRootCommit = response.isRootCommit || parentCount === 0;
  const isMergeCommit = response.isMergeCommit || parentCount >= 2;
  const hasHead = normalizedHeadOid.length > 0;
  const canAmend = hasHead && response.canAmendMessageOnly;
  const aiDiffParentOid = isRootCommit ? null : (normalizedParents[0] ?? null);

  const warningMessage = buildAmendPushedWarningMessage(
    response.isPushedToUpstream,
    response.upstreamRef,
  );

  const commitStructureNote = isRootCommit
    ? '当前 HEAD 为根提交（0 个父提交）：Amend 后仍保持为无父根提交，AI 生成将相对空树（Empty Tree）计算变更范围。'
    : isMergeCommit
      ? `当前 HEAD 为多父合并提交（${parentCount} 个父提交）：Amend 将保留原有全部父提交关系，AI 生成将相对首父（HEAD^1）计算变更范围。`
      : null;

  return {
    repoId: response.repoId,
    stateVersion: response.stateVersion,
    indexVersion: response.indexVersion,
    headOid: normalizedHeadOid,
    parentOids: Object.freeze([...normalizedParents]),
    parentCount,
    subject: response.subject,
    body: response.body,
    headSubject: response.subject,
    headBody: response.body,
    hasHead,
    canAmend,
    canAmendMessageOnly: response.canAmendMessageOnly,
    allowMessageOnlyAmend: response.canAmendMessageOnly,
    isRootCommit,
    isMergeCommit,
    isPushedToUpstream: response.isPushedToUpstream,
    upstreamRef: response.upstreamRef,
    warningMessage,
    aiDiffParentOid,
    commitStructureNote,
  };
}

/** 统一评估当前仓库是否禁用 Amend 并给出清晰中文原因（允许 Amend 时返回 null） */
export function getAmendUnavailableReason(context: {
  hasRepo?: boolean;
  headKind?: HeadKind | null;
  operationKind?: RepoOperationKind | null;
  conflictCount?: number;
  baseline?: AmendBaselineState | null;
}): string | null {
  if (context.hasRepo === false) {
    return '请先打开本地仓库后再启用 Amend';
  }
  if (context.headKind === 'Unborn') {
    return '空仓库（Unborn HEAD）尚无历史提交，无法执行 Amend';
  }
  if ((context.conflictCount ?? 0) > 0) {
    return '工作区存在未解决冲突，请先解决冲突后再执行 Amend';
  }
  if (context.operationKind && context.operationKind !== 'None') {
    switch (context.operationKind) {
      case 'Merging':
        return '当前正在进行 Merge 操作，无法执行 Amend';
      case 'Rebasing':
        return '当前正在进行 Rebase 操作，无法执行 Amend';
      case 'CherryPicking':
        return '当前正在进行 Cherry-pick 操作，无法执行 Amend';
      case 'Reverting':
        return '当前正在进行 Revert 操作，无法执行 Amend';
    }
  }
  if (context.baseline !== undefined && context.baseline !== null) {
    if (!context.baseline.hasHead) {
      return '当前仓库尚无历史提交，无法执行 Amend';
    }
    if (!context.baseline.canAmend) {
      return '当前仓库状态不允许执行 Amend（存在进行中操作或未解决冲突）';
    }
  }
  return null;
}
