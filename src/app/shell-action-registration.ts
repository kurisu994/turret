// 主壳统一动作注册：生产交付动作链 + 视图/Amend/分支/同步/Clone 兜底处理器，与工具栏和原生菜单共用同一能力语义（10F/11C/11D）。
import type { FileStatusEntry, PullStrategy } from '$lib/ipc';
import {
  actionsStore,
  type ProductionDiffViewMode,
  type ProductionShellActionEffects,
  type ProductionShellActionState,
} from '$stores/actions.svelte';
import { repoStore } from '$stores/repo.svelte';
import { resolveSelectedFileTogglePaths } from './file-selection';

/** 主壳动作注册显式依赖 */
export interface ShellActionRegistrationDeps {
  getDiffViewMode: () => ProductionDiffViewMode;
  setDiffViewMode: (mode: ProductionDiffViewMode) => void;
  getIgnoreWhitespace: () => boolean;
  setIgnoreWhitespace: (next: boolean) => void;
  getSidebarVisible: () => boolean;
  setSidebarVisible: (visible: boolean) => void;
  getSettingsOpen: () => boolean;
  setSettingsOpen: (open: boolean) => void;
  getRepoIdentitySaving: () => boolean;
  getOpenQuicklyOpen: () => boolean;
  openOpenQuicklyPanel: () => void;
  closeOpenQuicklyPanel: () => void;
  getShellNotice: () => string | null;
  setShellNotice: (notice: string | null) => void;
  getSelectedFileEntry: () => FileStatusEntry | null;
  getIsAnyOperationBusy: () => boolean;
  getActivePullStrategy: () => PullStrategy;
  getStageablePaths: (files: readonly FileStatusEntry[]) => readonly string[];
  getUnstageablePaths: (files: readonly FileStatusEntry[]) => readonly string[];
  switchToWorkingCopyView: () => void;
  switchToHistoryView: () => void;
  switchToBookmarksView: () => void;
  handleToggleAmendAction: () => Promise<void>;
  handleCommitAction: () => Promise<void>;
  runStageOrUnstagePaths: (kind: 'stage' | 'unstage', paths: string[]) => Promise<void>;
  runRepoOperationExit: (action: 'continue' | 'skip' | 'abort') => Promise<void>;
  runSyncFetch: () => Promise<unknown>;
  runSyncPull: (options?: { strategy?: PullStrategy }) => Promise<unknown>;
  runSyncPush: () => Promise<unknown>;
  openNewBranchDialog: (startPoint?: string | null) => void;
  openCheckoutBranchDialog: () => void;
  openCloneDialogFromAction: () => void;
  minimizeNativeWindow: () => Promise<void>;
  flushAndCloseNativeWindow: (forceDestroy: boolean) => Promise<void>;
}

/** 注册生产主壳动作与兜底处理器，返回统一解绑函数 */
export function buildShellActionState(deps: ShellActionRegistrationDeps): ProductionShellActionState {
  return {
    getActiveView: () => 'working_copy',
    setActiveView: (_view) => {
      deps.switchToWorkingCopyView();
    },
    getDiffViewMode: () => deps.getDiffViewMode(),
    setDiffViewMode: (mode) => {
      deps.setDiffViewMode(mode);
    },
    getIgnoreWhitespace: () => deps.getIgnoreWhitespace(),
    setIgnoreWhitespace: (next) => {
      deps.setIgnoreWhitespace(next);
    },
    getSidebarVisible: () => deps.getSidebarVisible(),
    setSidebarVisible: (visible) => {
      deps.setSidebarVisible(visible);
    },
    getSettingsOpen: () => deps.getSettingsOpen(),
    setSettingsOpen: (open) => {
      if (!open && deps.getRepoIdentitySaving()) {
        deps.setShellNotice(
          '正在保存单仓身份配置，请等待保存完成后再关闭设置面板。',
        );
        return;
      }
      deps.setSettingsOpen(open);
    },
    getOpenQuicklyOpen: () => deps.getOpenQuicklyOpen(),
    setOpenQuicklyOpen: (open) => {
      if (open) {
        deps.openOpenQuicklyPanel();
      } else {
        deps.closeOpenQuicklyPanel();
      }
    },
    getShellNotice: () => deps.getShellNotice(),
    setShellNotice: (notice) => {
      deps.setShellNotice(notice);
    },
  };
}

export function buildShellActionEffects(deps: ShellActionRegistrationDeps): ProductionShellActionEffects {
  return {
    onStageAll: async () => {
      const snap = repoStore.snapshot;
      if (!snap) {
        return;
      }
      const paths = deps.getStageablePaths(snap.files);
      if (paths.length > 0) {
        await deps.runStageOrUnstagePaths('stage', [...paths]);
      }
    },
    onUnstageAll: async () => {
      const snap = repoStore.snapshot;
      if (!snap) {
        return;
      }
      const paths = deps.getUnstageablePaths(snap.files);
      if (paths.length > 0) {
        await deps.runStageOrUnstagePaths('unstage', [...paths]);
      }
    },
    onToggleStageSelected: async () => {
      const snap = repoStore.snapshot;
      const entry = deps.getSelectedFileEntry();
      if (!snap || !entry || deps.getIsAnyOperationBusy()) {
        return;
      }
      const { intent, paths } = resolveSelectedFileTogglePaths(entry);
      if (paths.length === 0) {
        return;
      }
      if (intent === 'stage' && !snap.allowedActions.canStage) {
        return;
      }
      if (intent === 'unstage' && !snap.allowedActions.canUnstage) {
        return;
      }
      await deps.runStageOrUnstagePaths(intent, paths);
    },
    onCommit: async () => {
      await deps.handleCommitAction();
    },
    onOperationContinue: async () => {
      await deps.runRepoOperationExit('continue');
    },
    onOperationSkip: async () => {
      await deps.runRepoOperationExit('skip');
    },
    onOperationAbort: async () => {
      await deps.runRepoOperationExit('abort');
    },
    onMinimizeWindow: async () => {
      await deps.minimizeNativeWindow();
    },
    onCloseWindow: async () => {
      await deps.flushAndCloseNativeWindow(false);
    },
    onQuitApp: async () => {
      await deps.flushAndCloseNativeWindow(true);
    },
  };
}

export function registerShellFallbackHandlers(deps: ShellActionRegistrationDeps): () => void {
  // 注册 M1.1 11B/11C 视图切换、Amend 切换、分支动作与生产同步动作处理器（若 ToolbarController 已注册带防重包装的同源处理器则不覆盖）
  const unregisters: Array<() => void> = [];
  unregisters.push(
    actionsStore.registerHandler('view.history', () => {
      deps.switchToHistoryView();
    }),
  );
  unregisters.push(
    actionsStore.registerHandler('window.bookmarks', () => {
      deps.switchToBookmarksView();
    }),
  );
  unregisters.push(
    actionsStore.registerHandler('repo.amend_toggle', async () => {
      await deps.handleToggleAmendAction();
    }),
  );
  unregisters.push(
    !actionsStore.hasHandler('remote.fetch')
      ? actionsStore.registerHandler('remote.fetch', async () => {
          await deps.runSyncFetch();
        })
      : () => {},
  );
  unregisters.push(
    !actionsStore.hasHandler('remote.pull')
      ? actionsStore.registerHandler('remote.pull', async () => {
          await deps.runSyncPull({ strategy: deps.getActivePullStrategy() });
        })
      : () => {},
  );
  unregisters.push(
    !actionsStore.hasHandler('remote.push')
      ? actionsStore.registerHandler('remote.push', async () => {
          await deps.runSyncPush();
        })
      : () => {},
  );
  unregisters.push(
    !actionsStore.hasHandler('branch.new')
      ? actionsStore.registerHandler('branch.new', () => {
          deps.openNewBranchDialog(null);
        })
      : () => {},
  );
  unregisters.push(
    !actionsStore.hasHandler('branch.checkout')
      ? actionsStore.registerHandler('branch.checkout', () => {
          deps.openCheckoutBranchDialog();
        })
      : () => {},
  );
  unregisters.push(
    !actionsStore.hasHandler('file.clone_repo')
      ? actionsStore.registerHandler('file.clone_repo', () => {
          deps.openCloneDialogFromAction();
        })
      : () => {},
  );

  return () => {
    for (const unregister of unregisters) {
      unregister();
    }
  };
}
