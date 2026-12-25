// 提交详情外部 props 与控制器同步逻辑（Runes 副作用纯函数化）
import type {
  CommitDetailsController,
  CommitDetailsState,
} from './commit-details-types';

/** 提交详情外部 prop 同步游标状态 */
export interface CommitDetailsPropSyncState {
  lastAppliedParentProp: string | null | undefined;
  lastAppliedIwProp: boolean | undefined;
}

/** 创建初始空同步游标状态 */
export function createCommitDetailsPropSyncState(): CommitDetailsPropSyncState {
  return {
    lastAppliedParentProp: undefined,
    lastAppliedIwProp: undefined,
  };
}

/** 同步外部 repoId/commitOid/parentOid 到提交详情控制器（保持原 $effect 语义） */
export function syncCommitDetailsTargetProps(params: {
  current: CommitDetailsController | null;
  state: CommitDetailsPropSyncState;
  hasRepoOrCommitProp: boolean;
  rawRepoId: string | null | undefined;
  rawCommitOid: string | null | undefined;
  nextParentProp: string | null | undefined;
  currentStateVer: number;
  currentIndexVer: number;
}): void {
  const {
    current,
    state,
    hasRepoOrCommitProp,
    rawRepoId,
    rawCommitOid,
    nextParentProp,
    currentStateVer,
    currentIndexVer,
  } = params;
  if (!hasRepoOrCommitProp) {
    return;
  }
  if (current === null) {
    const parentPropChanged =
      nextParentProp !== undefined && nextParentProp !== state.lastAppliedParentProp;
    if (parentPropChanged) {
      state.lastAppliedParentProp = nextParentProp;
    }
    return;
  }
  const prevState: CommitDetailsState = current.getState();
  const resolvedRepoId =
    rawRepoId !== undefined
      ? typeof rawRepoId === 'string' && rawRepoId.trim().length > 0
        ? rawRepoId.trim()
        : null
      : prevState.repoId;
  const resolvedCommitOid =
    rawCommitOid !== undefined
      ? typeof rawCommitOid === 'string' && rawCommitOid.trim().length > 0
        ? rawCommitOid.trim()
        : null
      : prevState.commitOid;

  // 切换仓库或提交时重置 parentOid 游标，避免切回旧提交时遗漏外部显式传入的 parentOid
  if (resolvedRepoId !== prevState.repoId || resolvedCommitOid !== prevState.commitOid) {
    state.lastAppliedParentProp = undefined;
  }

  const parentPropChanged =
    nextParentProp !== undefined && nextParentProp !== state.lastAppliedParentProp;
  if (parentPropChanged) {
    state.lastAppliedParentProp = nextParentProp;
  }

  void current.setCommit({
    repoId: resolvedRepoId,
    commitOid: resolvedCommitOid,
    ...(parentPropChanged ? { parentOid: nextParentProp } : {}),
    stateVersion: currentStateVer,
    indexVersion: currentIndexVer,
  });
}

/** 同步外部 ignoreWhitespace 开关到提交详情控制器 */
export function syncCommitDetailsIgnoreWhitespaceProp(params: {
  current: CommitDetailsController | null;
  state: CommitDetailsPropSyncState;
  nextIw: boolean | undefined;
  iwControlled: boolean;
  onSetLocalIgnoreWhitespace: (value: boolean) => void;
}): void {
  const { current, state, nextIw, iwControlled } = params;
  const shouldSync =
    nextIw !== undefined && (iwControlled || nextIw !== state.lastAppliedIwProp);
  if (!shouldSync) {
    return;
  }
  state.lastAppliedIwProp = nextIw;
  if (current !== null) {
    void current.setIgnoreWhitespace(nextIw);
  } else if (!iwControlled) {
    params.onSetLocalIgnoreWhitespace(nextIw);
  }
}
