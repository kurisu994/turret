// 原生菜单状态快照构建：将仓库/视图/Amend/分支/同步/侧栏/忽略空白状态投影为后端 menu.sync 载荷（10F/11B/11C）。
import {
  buildNativeMenuSyncItems,
  type FocusScope,
  type NativeMenuSyncPayload,
} from '$lib/actions';
import type { RepoSnapshot } from '$lib/ipc';
import type { ShellActiveView } from './shell-constants';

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
  activeView: ShellActiveView;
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
  canNewTagNow?: boolean;
  canManageRemotesNow?: boolean;
  /** 20C.3 当前仓库是否具备可撤销栈顶条目且允许打开撤销预览 */
  canUndoNow?: boolean;
  /** 20C.3 撤销预览对话框是否正处于打开态（打开期间同时禁用 file.open_repo 等切换仓库/上下文菜单动作，W1B-R1-P0-01） */
  isUndoPreviewOpen?: boolean;
  /** 是否有模态确认框打开（打开期间阻断全部背景写菜单项，R2-P1-07） */
  isModalOpen?: boolean;
  /** 当前活跃仓库是否处于前端或后端恢复锁（恢复期间阻断全部工作区写菜单项并保留 Refresh 可用，R2-P1-07） */
  needsRecovery?: boolean;
  /** 精准远端同步阻断态（仅受忙碌、恢复锁与工作副本危险确认模态约束，避免 branch-op-dialog 误伤同步菜单项，R3-P1-05） */
  isSyncWriteBlocked?: boolean;
  canStageNow?: boolean;
  canUnstageNow?: boolean;
  canContinueOperationNow?: boolean;
  canSkipOperationNow?: boolean;
  canAbortOperationNow?: boolean;
  canAmendToggleNow?: boolean;
  isCheckedFallback: (actionId: string) => boolean;
}

/** 模态对话框（含撤销预览）打开期间须同步禁用、禁止创建下层模态框或切换视图上下文的原生菜单动作集合（W1B-R1-P0-01） */
const MODAL_BLOCKED_CONTEXT_ACTION_IDS: ReadonlySet<string> = new Set([
  'repo.open_quickly',
  'file.clone_repo',
  'app.settings',
  'window.bookmarks',
  'view.working_copy',
  'view.history',
  'view.stashes',
]);

/** 撤销预览打开期间额外禁止切换仓库上下文的原生菜单动作集合（保留既有分支/标签弹窗切仓测试兼容，W1B-R1-P0-01） */
const UNDO_PREVIEW_BLOCKED_ACTION_IDS: ReadonlySet<string> = new Set([
  'file.open_repo',
]);

/** 构建原生菜单同步载荷并序列化为去重指纹 */
export function buildNativeMenuSyncPayload(input: NativeMenuSyncInput): {
  repoId: string | null;
  serialized: string;
} {
  const snap = input.snapshot;
  const undoPreviewOpen = input.isUndoPreviewOpen === true;
  const modalBlocked = input.isModalOpen === true || undoPreviewOpen;
  const writeBlocked = modalBlocked || input.needsRecovery === true;
  const syncBlocked =
    input.isSyncWriteBlocked !== undefined
      ? input.isSyncWriteBlocked === true || input.needsRecovery === true
      : writeBlocked;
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

  const canStage =
    (input.canStageNow ?? (snap !== null && snap.allowedActions.canStage)) &&
    !writeBlocked;
  const canUnstage =
    (input.canUnstageNow ?? (snap !== null && snap.allowedActions.canUnstage)) &&
    !writeBlocked;
  const canContinueOperation =
    (input.canContinueOperationNow ??
      (snap !== null && snap.allowedActions.canContinueOperation)) &&
    !writeBlocked;
  const canSkipOperation =
    (input.canSkipOperationNow ??
      (snap !== null &&
        snap.operationKind !== 'Merging' &&
        snap.allowedActions.canSkipOperation)) &&
    !writeBlocked;
  const canAbortOperation =
    (input.canAbortOperationNow ??
      (snap !== null && snap.allowedActions.canAbortOperation)) &&
    !writeBlocked;
  const canAmendToggle =
    (input.canAmendToggleNow ??
      (snap !== null &&
        !input.isBusy &&
        (input.amendActive || input.canAmendCurrentRepo))) &&
    !writeBlocked;

  const rawItems = buildNativeMenuSyncItems(ctx, {
    actionIds: input.actionIds,
    isChecked: (id) => {
      switch (id) {
        case 'view.working_copy':
          return input.activeView === 'working_copy';
        case 'view.history':
          return input.activeView === 'history';
        case 'view.stashes':
          return input.activeView === 'stashes';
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
    canCommit: input.canCommitNow && !input.amendBaselineLoading && !writeBlocked,
    canStage,
    canUnstage,
    canContinueOperation,
    canSkipOperation,
    canAbortOperation,
    canAiGenerate: input.canAiGenerateNow && !writeBlocked,
    canAmendToggle,
    canFetch: input.canFetchNow && !syncBlocked,
    canPull: input.canPullNow && !syncBlocked,
    canPush: input.canPushNow && !syncBlocked,
  });

  // 与工具栏 Branch.svelte 完全对齐 branch.new / branch.checkout 启用态，同时确保恢复锁/模态期间保留 repo.refresh 可用
  const items = rawItems.map((item) => {
    if (item.id === 'branch.new') {
      return {
        ...item,
        enabled: item.enabled && input.canNewBranchNow && !writeBlocked,
      };
    }
    if (item.id === 'branch.checkout') {
      return {
        ...item,
        enabled: item.enabled && input.canCheckoutBranchNow && !writeBlocked,
      };
    }
    if (item.id === 'repo.stash_save') {
      return {
        ...item,
        enabled: item.enabled && snap !== null && !input.isBusy && !writeBlocked,
      };
    }
    if (item.id === 'tag.new') {
      const canTag =
        input.canNewTagNow !== undefined
          ? input.canNewTagNow
          : snap !== null &&
            snap.headKind !== 'Unborn' &&
            snap.headOid !== null &&
            !input.isBusy;
      return {
        ...item,
        enabled: item.enabled && canTag && !writeBlocked,
      };
    }
    if (item.id === 'remote.manage') {
      const canManage =
        input.canManageRemotesNow !== undefined
          ? input.canManageRemotesNow
          : snap !== null && !input.isBusy;
      return {
        ...item,
        enabled: item.enabled && canManage && !writeBlocked,
      };
    }
    if (item.id === 'edit.undo') {
      const canUndo = input.canUndoNow === true;
      return {
        ...item,
        enabled: item.enabled && canUndo && !writeBlocked,
      };
    }
    if (
      (modalBlocked && MODAL_BLOCKED_CONTEXT_ACTION_IDS.has(item.id)) ||
      (undoPreviewOpen && UNDO_PREVIEW_BLOCKED_ACTION_IDS.has(item.id))
    ) {
      return {
        ...item,
        enabled: false,
      };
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
