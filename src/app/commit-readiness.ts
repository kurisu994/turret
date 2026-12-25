import type { RepoSnapshot } from '$lib/ipc';
import type { DraftStore } from '$stores/draft.svelte';

// 提交与仅改说明 Amend 的统一就绪门控（R1-P1-01 / R1-P1-04）。

  /**
   * 统一判定当前仓库是否处于“已就绪且允许仅修改提交说明的 Amend”状态（R1-P1-01 & R1-P1-04）：
   * 严禁对空基准、HEAD 漂移未确认或仓库不匹配的状态放行，供 App 提交/AI/快捷键/菜单与 Toolbar 共用。
   */
  export function isAmendMessageOnlyReady(
    draft: Pick<
      DraftStore,
      | 'amend'
      | 'canAmendCurrentRepo'
      | 'canAmendMessageOnlyNow'
      | 'amendBaselineLoading'
      | 'isAmendBaselineReadyFor'
    >,
    snapshot: RepoSnapshot | null,
  ): boolean {
    if (
      snapshot === null ||
      !draft.amend ||
      !draft.canAmendCurrentRepo ||
      draft.amendBaselineLoading
    ) {
      return false;
    }
    return draft.canAmendMessageOnlyNow && draft.isAmendBaselineReadyFor(snapshot);
  }

  /**
   * 统一判定当前仓库是否满足提交门控（R1-P1-01 & R1-P1-04）：
   * - 非 Amend：遵循后端 `allowedActions.canCommit`；
   * - Amend：强制要求 `isAmendBaselineReadyFor(snapshot)`，且具备暂存变更（无冲突）或允许仅修改说明。
   */
  export function isRepoCommitReady(
    draft: Pick<
      DraftStore,
      | 'repoId'
      | 'amend'
      | 'canAmendCurrentRepo'
      | 'canAmendMessageOnlyNow'
      | 'amendBaselineLoading'
      | 'isAmendBaselineReadyFor'
    >,
    snapshot: RepoSnapshot | null,
  ): boolean {
    if (snapshot === null || draft.repoId !== snapshot.repoId) {
      return false;
    }
    if (!draft.amend) {
      return snapshot.allowedActions.canCommit;
    }
    if (draft.amendBaselineLoading || !draft.isAmendBaselineReadyFor(snapshot)) {
      return false;
    }
    if (snapshot.conflictCount > 0) {
      return false;
    }
    return (
      snapshot.allowedActions.canCommit ||
      (draft.canAmendCurrentRepo && draft.canAmendMessageOnlyNow)
    );
  }
