// 仓库快照落库后的跨 Store 同步：焦点/文件选择/Diff 基准、Amend 元数据、切仓瞬态清理、引用树与布局恢复。
import type { DiffBasis, RepoSnapshot } from '$lib/ipc';
import { actionsStore } from '$stores/actions.svelte';
import { draftStore } from '$stores/draft.svelte';
import type { FocusStore } from '$stores/focus.svelte';
import { repoStore } from '$stores/repo.svelte';
import type { ShellActiveView } from './shell-constants';
import { resolveFileAndDiffBasisAfterSnapshot } from './file-selection';
import type { RepoOperationState } from './repo-operation-state.svelte';
import {
  removeRepoFromExternalWindowRegistry,
  type ExternalOpenWindowRegistry,
} from './window-registry';

/** 快照应用后已记录的上一次仓库元信息 */
export interface AppliedRepoMeta {
  repoId: string;
  headKind: RepoSnapshot['headKind'];
  headBranch: string | null;
  headOid: string | null;
  stateVersion: number;
}

/** 快照落库同步显式依赖 */
export interface SnapshotSyncControllerDeps {
  focusStore: FocusStore;
  repoOperationState: RepoOperationState;
  getHasUpstream: () => boolean;
  getIsAnyOperationBusy: () => boolean;
  getSelectedFilePath: () => string | null;
  setSelectedFilePath: (path: string | null) => void;
  getDiffBasis: () => DiffBasis;
  setDiffBasis: (basis: DiffBasis) => void;
  getLastAppliedRepoMeta: () => AppliedRepoMeta | null;
  setLastAppliedRepoMeta: (meta: AppliedRepoMeta | null) => void;
  cancelVerticalDrag: () => void;
  resetRefsForRepoSwitch: () => void;
  resetRemotesTagsForRepoSwitch?: () => void;
  loadRemotesForActiveRepo?: (
    repoId: string,
    expectedGen: number,
  ) => Promise<unknown>;
  loadTagsForActiveRepo?: (
    repoId: string,
    expectedGen: number,
  ) => Promise<unknown>;
  /** 快照刷新或切换活跃仓库后同步当前仓库的撤销栈摘要状态（20C.3） */
  syncUndoForSnapshot?: (
    nextSnap: RepoSnapshot,
    switchedRepo: boolean,
  ) => void;
  bumpHistoryRefreshSeq: () => void;
  bumpStashRefreshSeq?: () => void;
  setHistoryRefName: (ref: string | null) => void;
  setSelectedCommitOid: (oid: string | null) => void;
  resetBranchCreateDialogState: () => void;
  resetWave4Dialogs?: () => void;
  setBranchOpDialog: (dialog: null) => void;
  getActiveView: () => ShellActiveView;
  setActiveView?: (view: ShellActiveView) => void;
  setBookmarksSnapshot: (snapshot: null) => void;
  setExternalBookmarksSnapshot: (snapshot: null) => void;
  getExternalOpenWindowRegistry: () => ExternalOpenWindowRegistry;
  setExternalOpenWindowRegistry: (next: ExternalOpenWindowRegistry) => void;
  loadRefsForActiveRepo: (
    repoId: string,
    expectedGen: number,
    options?: {
      invalidateHistoryOnRefChange?: boolean;
      snapshotOverride?: RepoSnapshot;
    },
  ) => Promise<unknown>;
  loadAndRestoreRepoLayout: (
    repoId: string | null,
    targetSelectionEpoch?: number,
  ) => Promise<void>;
}

/** 创建快照落库同步控制器 */
export function createSnapshotSyncController(deps: SnapshotSyncControllerDeps) {
  /** 将最新仓库快照统一同步至 repoStore、focusStore、draftStore（含 Amend 元数据）、历史/引用定向失效与布局（P1-04 / 11B R1-P1-15） */
  function syncStoresAfterSnapshotApplied(
    nextSnap: RepoSnapshot,
    switchedRepo: boolean,
    options?: {
      skipRefsReload?: boolean;
      skipRemotesReload?: boolean;
      skipTagsReload?: boolean;
      skipMetadataReload?: boolean;
      refreshFailed?: boolean;
    },
  ): void {
    deps.focusStore.syncFromRepoSnapshot(nextSnap, {
      hasUpstream: deps.getHasUpstream(),
      isBusy: deps.getIsAnyOperationBusy(),
    });

    const syncedSelection = resolveFileAndDiffBasisAfterSnapshot({
      files: nextSnap.files,
      currentSelectedPath: deps.getSelectedFilePath(),
      currentBasis: deps.getDiffBasis(),
      switchedRepo,
    });
    deps.setSelectedFilePath(syncedSelection.selectedPath);
    deps.setDiffBasis(syncedSelection.diffBasis);

    const prevMeta = deps.getLastAppliedRepoMeta();
    const headChanged =
      switchedRepo ||
      prevMeta === null ||
      prevMeta.repoId !== nextSnap.repoId ||
      prevMeta.headOid !== nextSnap.headOid ||
      prevMeta.headBranch !== nextSnap.headBranch ||
      prevMeta.headKind !== nextSnap.headKind;
    const stateVersionAdvanced =
      !switchedRepo &&
      prevMeta !== null &&
      prevMeta.repoId === nextSnap.repoId &&
      nextSnap.stateVersion > prevMeta.stateVersion;

    deps.setLastAppliedRepoMeta({
      repoId: nextSnap.repoId,
      headKind: nextSnap.headKind,
      headBranch: nextSnap.headBranch,
      headOid: nextSnap.headOid,
      stateVersion: nextSnap.stateVersion,
    });

    if (switchedRepo) {
      deps.cancelVerticalDrag();
      // W4B-R1-P1-05：切入曾处于未核实远端/Prune 状态的仓库时，为新会话立即重建双确认恢复锁
      deps.repoOperationState.rehydratePersistentRecoveryForSession?.(
        nextSnap.repoId,
        repoStore.selectionGeneration,
      );
      // C-R1-P1-09：切仓后按新活跃仓库同步忙碌态，旧仓在途同步/分支操作绝不阻塞新仓
      deps.repoOperationState.syncRepoStoreBusyForActiveRepo();
      draftStore.resetForRepoSwitch(
        nextSnap.repoId,
        nextSnap.indexVersion,
        nextSnap.headOid,
      );
      draftStore.syncRepoMetadata(nextSnap);
      actionsStore.setChecked('repo.amend_toggle', draftStore.amend);

      // 切换仓库时彻底清空旧仓历史列表、选中提交详情、引用缓存、远端/标签缓存与分支对话框瞬态，杜绝跨仓误操作
      deps.resetRefsForRepoSwitch();
      deps.resetRemotesTagsForRepoSwitch?.();
      deps.setHistoryRefName(null);
      deps.setSelectedCommitOid(null);
      deps.bumpHistoryRefreshSeq();
      deps.bumpStashRefreshSeq?.();
      deps.resetBranchCreateDialogState();
      deps.resetWave4Dialogs?.();
      deps.setBranchOpDialog(null);
      if (deps.getActiveView() === 'bookmarks') {
        deps.setActiveView?.('working_copy');
        actionsStore.setChecked('view.working_copy', true);
      }
      if (deps.getActiveView() !== 'bookmarks') {
        deps.setBookmarksSnapshot(null);
        deps.setExternalBookmarksSnapshot(null);
      }
      deps.setExternalOpenWindowRegistry(
        removeRepoFromExternalWindowRegistry(
          deps.getExternalOpenWindowRegistry(),
          nextSnap.repoId,
        ),
      );
      if (options?.skipRefsReload !== true) {
        void deps.loadRefsForActiveRepo(nextSnap.repoId, repoStore.selectionGeneration, {
          invalidateHistoryOnRefChange: false,
        });
      }
      if (options?.skipMetadataReload !== true) {
        if (options?.skipRemotesReload !== true) {
          void deps.loadRemotesForActiveRepo?.(
            nextSnap.repoId,
            repoStore.selectionGeneration,
          );
        }
        if (options?.skipTagsReload !== true) {
          void deps.loadTagsForActiveRepo?.(
            nextSnap.repoId,
            repoStore.selectionGeneration,
          );
        }
      }
      void deps.loadAndRestoreRepoLayout(nextSnap.repoId, repoStore.selectionGeneration);
      deps.syncUndoForSnapshot?.(nextSnap, true);
    } else {
      // 同仓刷新同样同步 draftStore 元数据与 HEAD OID，确保位于 History/Bookmarks 视图时也能及时作废过期 Amend 基准
      draftStore.syncRepoSnapshot(nextSnap);
      actionsStore.setChecked('repo.amend_toggle', draftStore.amend);

      // R1-P1-15 & P2-01 & P2-03：同仓外部 HEAD 或分支变化时清除旧分支非快进提示；
      // 同仓 HEAD 未变且本次快照并非降级刷新失败响应时，仅登记「快照刷新已实际接纳」（覆盖同版本手动刷新与版本推进），
      // 严禁仅凭 stateVersion 推进提前清除拒推刷新告警，须与引用树刷新双确认后方可清除。
      if (headChanged) {
        deps.repoOperationState.setRepoNonFastForwardState(nextSnap.repoId, false);
        deps.bumpHistoryRefreshSeq();
        deps.bumpStashRefreshSeq?.();
        if (options?.skipRefsReload !== true) {
          void deps.loadRefsForActiveRepo(nextSnap.repoId, repoStore.selectionGeneration, {
            invalidateHistoryOnRefChange: false,
          });
        }
      } else {
        if (options?.refreshFailed !== true) {
          deps.repoOperationState.recordNonFastForwardSnapshotRefreshed(
            nextSnap.repoId,
            {
              selectionGeneration: repoStore.selectionGeneration,
              stateVersion: nextSnap.stateVersion,
            },
          );
        }
        if (stateVersionAdvanced && options?.skipRefsReload !== true) {
          void deps.loadRefsForActiveRepo(nextSnap.repoId, repoStore.selectionGeneration, {
            invalidateHistoryOnRefChange: true,
          });
        }
      }

      // W4B-R1-P1-04：独立元数据（Remotes / Tags）刷新与引用树复用解耦；
      // 只要同仓快照有效落库且非 refreshFailed，无论 skipRefsReload 或同版本手动刷新，均按需刷新 Remotes 与 Tags
      if (
        options?.refreshFailed !== true &&
        options?.skipMetadataReload !== true
      ) {
        if (options?.skipRemotesReload !== true) {
          void deps.loadRemotesForActiveRepo?.(
            nextSnap.repoId,
            repoStore.selectionGeneration,
          );
        }
        if (options?.skipTagsReload !== true) {
          void deps.loadTagsForActiveRepo?.(
            nextSnap.repoId,
            repoStore.selectionGeneration,
          );
        }
      }
      if (options?.refreshFailed !== true) {
        deps.syncUndoForSnapshot?.(nextSnap, false);
      }
    }
  }

  return { syncStoresAfterSnapshotApplied };
}
