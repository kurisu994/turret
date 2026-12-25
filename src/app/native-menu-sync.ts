// 原生菜单状态快照构建：将仓库/视图/Amend/分支/同步/侧栏/忽略空白状态投影为后端 menu.sync 载荷（10F/11B/11C）。
import {
  buildNativeMenuSyncItems,
  type FocusScope,
  type NativeMenuSyncPayload,
} from '$lib/actions';
import type { RepoSnapshot } from '$lib/ipc';

/** 原生菜单同步输入（由主壳响应式效果读取并传入，保证依赖完整追踪） */
export interface NativeMenuSyncInput {
  actionIds: readonly string[];
  snapshot: RepoSnapshot | null;
  repoId: string | null;
  selectionEpoch: number;
  windowLabel: string;
  focusScope: FocusScope;
  isTextInputFocused: boolean;
  isBusy: boolean;
  allowMessageOnlyAmend: boolean;
  hasSelection: boolean;
  hasStagedChanges: boolean;
  hasUnstagedChanges: boolean;
  hasActiveOperation: boolean;
  hasUpstream: boolean;
  activeView: 'working_copy' | 'history' | 'bookmarks';
  diffViewMode: 'unified' | 'split';
  ignoreWhitespace: boolean;
  sidebarVisible: boolean;
  amendActive: boolean;
  canAmendCurrentRepo: boolean;
  amendBaselineLoading: boolean;
  canCommitNow: boolean;
  canAiGenerateNow: boolean;
  canFetchNow: boolean;
  canPullNow: boolean;
  canPushNow: boolean;
  canNewBranchNow: boolean;
  canCheckoutBranchNow: boolean;
  isCheckedFallback: (actionId: string) => boolean;
}

/** 构建原生菜单同步载荷并序列化为去重指纹 */
export function buildNativeMenuSyncPayload(input: NativeMenuSyncInput): {
  repoId: string | null;
  serialized: string;
} {
  const snap = input.snapshot;
  const ctx = {
    focusScope: input.focusScope,
    isTextInputFocused: input.isTextInputFocused,
    hasRepo: snap !== null,
    hasSelection: input.hasSelection,
    hasStagedChanges: input.hasStagedChanges,
    hasUnstagedChanges: input.hasUnstagedChanges,
    hasActiveOperation: input.hasActiveOperation,
    hasUpstream: input.hasUpstream,
    isBusy: input.isBusy,
    allowMessageOnlyAmend: input.allowMessageOnlyAmend,
  };

  const rawItems = buildNativeMenuSyncItems(ctx, {
    actionIds: input.actionIds,
    isChecked: (id) => {
      switch (id) {
        case 'view.working_copy':
          return input.activeView === 'working_copy';
        case 'view.history':
          return input.activeView === 'history';
        case 'repo.amend_toggle':
          return input.amendActive;
        case 'view.diff_unified':
          return input.diffViewMode === 'unified';
        case 'view.diff_split':
          return input.diffViewMode === 'split';
        case 'view.ignore_whitespace':
          return input.ignoreWhitespace;
        case 'view.toggle_sidebar':
          return input.sidebarVisible;
        default:
          return input.isCheckedFallback(id);
      }
    },
    canCommit: input.canCommitNow && !input.amendBaselineLoading,
    canStage: snap !== null && snap.allowedActions.canStage,
    canUnstage: snap !== null && snap.allowedActions.canUnstage,
    canContinueOperation: snap !== null && snap.allowedActions.canContinueOperation,
    canSkipOperation:
      snap !== null &&
      snap.operationKind !== 'Merging' &&
      snap.allowedActions.canSkipOperation,
    canAbortOperation: snap !== null && snap.allowedActions.canAbortOperation,
    canAiGenerate: input.canAiGenerateNow,
    canAmendToggle:
      snap !== null && !input.isBusy && (input.amendActive || input.canAmendCurrentRepo),
    canFetch: input.canFetchNow,
    canPull: input.canPullNow,
    canPush: input.canPushNow,
  });

  // 与工具栏 Branch.svelte 完全对齐 branch.new / branch.checkout 启用态
  const items = rawItems.map((item) => {
    if (item.id === 'branch.new') {
      return { ...item, enabled: item.enabled && input.canNewBranchNow };
    }
    if (item.id === 'branch.checkout') {
      return { ...item, enabled: item.enabled && input.canCheckoutBranchNow };
    }
    return item;
  });

  const payload: NativeMenuSyncPayload = {
    windowLabel: input.windowLabel,
    repoId: input.repoId,
    selectionEpoch: input.selectionEpoch,
    items,
  };
  return { repoId: input.repoId, serialized: JSON.stringify(payload) };
}
