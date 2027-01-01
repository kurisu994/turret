// 远端同步执行前校验与 Publish 门控：忙态隔离、三态上游、Detached/Unborn 拦截与 refs 一致性（11C R2）。
import type { PullStrategy, RefTreeSnapshot, RepoSnapshot } from '$lib/ipc';
import { draftStore } from '$stores/draft.svelte';
import {
  deriveRepoUpstreamStatus,
  isRefTreeConsistentWithSnapshot,
} from './ref-tree';
import type { ShellNoticeInput } from './branch-operation-feedback';
import type { SyncOperationKind } from './sync-outcome';
import type { LoadRefsOptions } from './branch-operation-support';

/** 同步操作参数（fetch/pull/push 共用） */
export interface SyncOperationOptions {
  remoteName?: string | null;
  explicitRemote?: boolean;
  branchName?: string | null;
  prune?: boolean;
  strategy?: PullStrategy;
  setUpstream?: boolean;
  publish?: boolean;
  /** 允许在强推远端不确定态恢复锁期间执行只读 Fetch 核对目标远端（W3B-R1-P1-05） */
  allowDuringForcePushRecovery?: boolean;
}

/** 同步预检显式依赖 */
export interface SyncPreflightDeps {
  getActiveRepoRefs: () => RefTreeSnapshot | null;
  getActivePullStrategy: () => PullStrategy;
  setNotice: (notice: ShellNoticeInput) => void;
  switchToWorkingCopyView: () => void;
  loadRefsForActiveRepo: (
    repoId: string,
    expectedGen: number,
    options?: LoadRefsOptions,
  ) => Promise<RefTreeSnapshot | null>;
}

/** 通过预检后的同步执行计划 */
export interface SyncExecutionPlan {
  shouldPublish: boolean;
  shouldSetUpstream: boolean;
  effectivePullStrategy: PullStrategy;
}

/** 执行同步前统一门控；返回 null 表示已按既有语义阻断并给出提示 */
export function resolveSyncPreflight(
  kind: SyncOperationKind,
  snap: RepoSnapshot,
  options: SyncOperationOptions | undefined,
  deps: SyncPreflightDeps,
  targetRepoId: string,
  capturedGen: number,
): SyncExecutionPlan | null {
  const verifiedRefsConsistent = isRefTreeConsistentWithSnapshot(
    snap,
    deps.getActiveRepoRefs(),
  );
  const verifiedUpstreamStatus = deriveRepoUpstreamStatus(
    snap,
    deps.getActiveRepoRefs(),
    draftStore.amendBaseline,
  );

  if (kind === 'pull') {
    if (snap.operationKind !== 'None' || snap.conflictCount > 0) {
      deps.switchToWorkingCopyView();
      deps.setNotice(
        `当前仓库处于 ${snap.operationKind} 状态（${snap.conflictCount} 处冲突），请先通过状态横幅解决冲突或中止流程后再执行 Pull。`,
      );
      return null;
    }
    if (snap.headKind === 'Detached') {
      deps.setNotice('当前处于分离头（Detached HEAD）状态，无法直接执行 Pull。');
      return null;
    }
    if (
      verifiedUpstreamStatus !== 'configured' &&
      !options?.remoteName &&
      !options?.branchName
    ) {
      deps.setNotice(
        verifiedUpstreamStatus === 'unknown'
          ? '正在确认上游跟踪分支状态，暂不可执行 Pull。'
          : '当前分支尚未配置上游远端跟踪分支，请先点击 Publish 发布或指定远端分支后再 Pull。',
      );
      return null;
    }
  }

  if (kind === 'push') {
    if (snap.headKind === 'Unborn' || snap.headOid === null) {
      deps.setNotice('当前仓库尚无提交（Unborn HEAD），无法执行 Push。');
      return null;
    }
    // P2-04：Detached HEAD 下无显式源分支禁止普通 Push 并给出清晰中文说明
    if (
      snap.headKind === 'Detached' &&
      (!options?.branchName || options.branchName.trim().length === 0)
    ) {
      deps.setNotice(
        '当前处于分离头（Detached HEAD）状态，无法直接执行普通 Push，请先创建或切换到本地分支后再推送。',
      );
      return null;
    }
    // C-R1-P1-13：发起 Publish 写前再次核验当前快照与 refs 事务一致，禁止过期 refs 诱导错误 Publish
    if (
      options?.publish === true &&
      (!verifiedRefsConsistent || verifiedUpstreamStatus !== 'none')
    ) {
      deps.setNotice(
        '当前引用树尚未与仓库快照同步，已阻止自动 Publish，正在刷新引用状态，请稍候重试。',
      );
      void deps.loadRefsForActiveRepo(targetRepoId, capturedGen, {
        invalidateHistoryOnRefChange: false,
      });
      return null;
    }
  }

  // C-R1-P1-13 严格三态与一致性门控：仅当快照与 refs 一致、明确无上游 ('none')、正常分支且显式请求 publish 时才执行 Publish
  const canExplicitPublish =
    verifiedRefsConsistent &&
    verifiedUpstreamStatus === 'none' &&
    snap.headKind === 'Normal' &&
    snap.headBranch !== null &&
    snap.headBranch.trim().length > 0;
  const shouldPublish =
    kind === 'push' && options?.publish === true && canExplicitPublish;
  const shouldSetUpstream =
    kind === 'push'
      ? options?.setUpstream !== undefined
        ? options.setUpstream && (shouldPublish || canExplicitPublish)
        : shouldPublish
      : false;
  const effectivePullStrategy: PullStrategy =
    options?.strategy ?? deps.getActivePullStrategy();

  return { shouldPublish, shouldSetUpstream, effectivePullStrategy };
}
