// 安全 Force-Push with Lease 前端模型与目标推导（12C.3）：
// - 从 RepoSnapshot + RefTreeSnapshot 精确推导本地分支、远端目标引用（refs/heads/<branch>）与预期远端 OID；
// - 复用 Wave 3A `validateForcePushWithLeaseRequest` 做对称前置校验，严格拦截嵌入明文凭据的推送地址；
// - 绝不自动降级为裸 `--force`。
import {
  validateForcePushWithLeaseRequest,
  type ForcePushWithLeaseRequest,
  type RepoSnapshot,
  type SyncAuthMode,
} from '$lib/ipc';
import type { RefTreeSnapshot } from '$lib/ipc_m11';

/** 可选远端 Force-Push 目标候选 */
export interface ForcePushTargetCandidate {
  readonly id: string;
  readonly remoteName: string;
  readonly remoteBranch: string;
  readonly remoteRef: string;
  readonly expectedRemoteOid: string;
  readonly fullRemoteRefName: string;
  readonly isUpstream: boolean;
}

/** 推导出的 Force-Push 上下文摘要 */
export interface ForcePushContextSummary {
  readonly hasRepo: boolean;
  readonly localBranch: string | null;
  readonly expectedLocalOid: string | null;
  readonly upstreamName: string | null;
  readonly candidates: readonly ForcePushTargetCandidate[];
  readonly defaultCandidate: ForcePushTargetCandidate | null;
  readonly remoteNames: readonly string[];
  /** 因后端无法唯一确定 refspec 映射（trackableBranchName 为空）而禁止自动生成的远端引用显示名列表 */
  readonly unmappedRemoteRefs: readonly string[];
}

/** 工具栏安全强推入口能力评估 */
export interface ForcePushEntryCapability {
  readonly enabled: boolean;
  readonly disabledReason: string | null;
}

/** 安全强推弹窗草稿校验入参 */
export interface ForcePushDraftInput {
  readonly repoId: string;
  readonly remoteName: string;
  readonly expectedPushUrl: string;
  readonly localBranch: string;
  readonly expectedLocalOid: string;
  readonly remoteRef: string;
  readonly expectedRemoteOid: string;
  readonly expectedStateVersion: number;
  readonly authMode?: SyncAuthMode;
}

/** 安全强推弹窗草稿校验结论 */
export interface ForcePushDraftValidation {
  readonly ok: boolean;
  readonly errors: readonly string[];
  readonly hasEmbeddedCredentials: boolean;
}

/**
 * 将后端已去除一次 `refs/heads/` 前缀的可信分支短名（如 `trackableBranchName` 或当前 `localBranch`）
 * 严格保留原文并执行一次明确前缀拼接为 `refs/heads/<shortBranch>`（W3B-R1-P1-03）：
 * - 严禁调用 `trim()` 改写包含尾部空白（如全角空格 U+3000）的合法 Git 分支短名，防止误映射到另一个分支；
 * - 若分支短名本身就是 `refs/heads/main`，返回 `refs/heads/refs/heads/main`，交由既有协议验证器拒绝，
 *   绝不误归一化为 `refs/heads/main` 导致覆盖普通分支。
 */
export function buildRemoteHeadRefFromTrustedShortBranch(
  shortBranch: string,
): string {
  if (shortBranch.length === 0) {
    return '';
  }
  return `refs/heads/${shortBranch}`;
}

/** 将弹窗输入框中的用户输入规范化为 `refs/heads/<branch>`（保留原文与空白字符以便验证器拒绝非法目标，W3B-R1-P1-03） */
export function toCanonicalRemoteHeadRef(userRemoteBranchOrRef: string): string {
  if (userRemoteBranchOrRef.length === 0) {
    return '';
  }
  if (userRemoteBranchOrRef.startsWith('refs/heads/')) {
    return userRemoteBranchOrRef;
  }
  return `refs/heads/${userRemoteBranchOrRef}`;
}

/** 从快照与引用树推导当前分支的安全 Force-Push 远端候选列表 */
export function deriveForcePushContextSummary(
  snapshot: RepoSnapshot | null,
  refs: RefTreeSnapshot | null,
): ForcePushContextSummary {
  if (snapshot === null) {
    return {
      hasRepo: false,
      localBranch: null,
      expectedLocalOid: null,
      upstreamName: null,
      candidates: [],
      defaultCandidate: null,
      remoteNames: [],
      unmappedRemoteRefs: [],
    };
  }

  const localBranch =
    snapshot.headKind === 'Normal' &&
    typeof snapshot.headBranch === 'string' &&
    snapshot.headBranch.length > 0
      ? snapshot.headBranch
      : null;
  const expectedLocalOid = snapshot.headOid;

  const headLocalEntry =
    refs !== null && localBranch !== null
      ? refs.localBranches.find((b) => b.shortName === localBranch) ??
        refs.localBranches.find((b) => b.isHead) ??
        null
      : null;
  const upstreamName = headLocalEntry?.upstreamFullName ?? null;

  const remoteNameSet = new Set<string>();
  const candidates: ForcePushTargetCandidate[] = [];
  const unmappedRemoteRefs: string[] = [];

  if (refs !== null) {
    for (const rb of refs.remoteBranches) {
      const remoteName =
        typeof rb.remoteName === 'string' && rb.remoteName.length > 0
          ? rb.remoteName
          : '';
      if (remoteName.length > 0) {
        remoteNameSet.add(remoteName);
      }
      // W3B-R1-P1-03：仅当后端 refspec 解析给出了明确且非空的 trackableBranchName 时才生成候选，
      // 严禁在 trackableBranchName 缺失时从显示短名猜测远端目标映射，且严禁对可信短名做 trim() 改写原文。
      const trackableBranch =
        typeof rb.trackableBranchName === 'string'
          ? rb.trackableBranchName
          : '';
      if (remoteName.length === 0 || trackableBranch.length === 0) {
        unmappedRemoteRefs.push(rb.shortName || rb.fullName);
        continue;
      }
      const isUpstream =
        upstreamName !== null &&
        (upstreamName === rb.shortName ||
          upstreamName === rb.fullName ||
          upstreamName === `${remoteName}/${trackableBranch}`);
      candidates.push({
        id: `${remoteName}:${trackableBranch}`,
        remoteName,
        remoteBranch: trackableBranch,
        remoteRef: buildRemoteHeadRefFromTrustedShortBranch(trackableBranch),
        expectedRemoteOid: rb.targetOid,
        fullRemoteRefName: `${remoteName}/${trackableBranch}`,
        isUpstream,
      });
    }
  }

  // 排序优先级：1) 当前本地分支显式上游；2) origin/<localBranch>；3) 任意远端同名分支；4) 其余按字母序
  candidates.sort((a, b) => {
    if (a.isUpstream !== b.isUpstream) {
      return a.isUpstream ? -1 : 1;
    }
    const aSameName = localBranch !== null && a.remoteBranch === localBranch;
    const bSameName = localBranch !== null && b.remoteBranch === localBranch;
    if (aSameName !== bSameName) {
      return aSameName ? -1 : 1;
    }
    const aOrigin = a.remoteName === 'origin';
    const bOrigin = b.remoteName === 'origin';
    if (aOrigin !== bOrigin) {
      return aOrigin ? -1 : 1;
    }
    return a.fullRemoteRefName.localeCompare(b.fullRemoteRefName);
  });

  const defaultCandidate = candidates[0] ?? null;

  return {
    hasRepo: true,
    localBranch,
    expectedLocalOid,
    upstreamName,
    candidates,
    defaultCandidate,
    remoteNames: Array.from(remoteNameSet).sort((a, b) => a.localeCompare(b)),
    unmappedRemoteRefs,
  };
}

/** 评估工具栏「安全强制推送（Force-Push with Lease）」菜单项是否可打开 */
export function evaluateForcePushEntryCapability(params: {
  readonly snapshot: RepoSnapshot | null;
  readonly isBusy?: boolean;
  readonly needsRecovery?: boolean;
  readonly recoveryReason?: string | null;
  readonly isSyncWriteBlocked?: boolean;
}): ForcePushEntryCapability {
  const { snapshot } = params;
  if (snapshot === null) {
    return {
      enabled: false,
      disabledReason: '当前无活动仓库',
    };
  }
  if (params.needsRecovery === true) {
    const reason =
      typeof params.recoveryReason === 'string' &&
      params.recoveryReason.trim().length > 0
        ? params.recoveryReason.trim()
        : '仓库状态待刷新恢复，请先点击「刷新恢复」核对后再执行安全强制推送';
    return {
      enabled: false,
      disabledReason: reason,
    };
  }
  if (params.isBusy === true || params.isSyncWriteBlocked === true) {
    return {
      enabled: false,
      disabledReason: '当前正在执行同步或写操作，请稍后再试',
    };
  }
  if (snapshot.headKind !== 'Normal' || !snapshot.headBranch || !snapshot.headOid) {
    return {
      enabled: false,
      disabledReason:
        snapshot.headKind === 'Detached'
          ? '当前处于分离头指针状态，请先检出本地分支再执行安全强制推送'
          : '当前仓库尚无有效本地分支或提交，不可执行安全强制推送',
    };
  }
  return {
    enabled: true,
    disabledReason: null,
  };
}

/** 使用 Wave 3A 对称校验器验证安全强推弹窗表单字段（绝不回显明文凭据） */
export function validateForcePushDialogDraft(
  draft: ForcePushDraftInput,
): ForcePushDraftValidation {
  const probeRequest: ForcePushWithLeaseRequest = {
    repoId: draft.repoId,
    remoteName: draft.remoteName,
    expectedPushUrl: draft.expectedPushUrl,
    localBranch: draft.localBranch,
    expectedLocalOid: draft.expectedLocalOid,
    remoteRef: draft.remoteRef,
    expectedRemoteOid: draft.expectedRemoteOid,
    authMode: draft.authMode ?? 'foregroundInteractive',
    operationId: 'force-push-draft-validation',
    expectedStateVersion: draft.expectedStateVersion,
  };

  const result = validateForcePushWithLeaseRequest(probeRequest);
  const hasEmbeddedCredentials = result.errors.some((err) =>
    err.includes('明文凭据') || err.includes('用户信息'),
  );
  return {
    ok: result.ok,
    errors: result.errors,
    hasEmbeddedCredentials,
  };
}
