// 主壳视图切换、侧边栏选择/检出路由、提交历史选中、文件选择、主题切换与侧边栏项目解析。
import type {
  BranchOperationResponse,
  CommitSummaryEntry,
  DiffBasis,
  FileStatusEntry,
  RefEntry,
  RefTreeSnapshot,
} from '$lib/ipc';
import { actionsStore } from '$stores/actions.svelte';
import {
  type SidebarSelectionItem,
} from '$stores/focus.svelte';
import { repoStore } from '$stores/repo.svelte';
import { resolveFullRefNameForEntry } from './ref-tree';
import type { ShellActiveView, ThemeMode } from './shell-constants';
import { resolveSidebarItemRefName } from './shell-projections';

/** 将应用壳主题模式同步写入文档根节点 data-theme（auto 时移除属性以跟随系统偏好） */
export function syncDocumentThemeDataset(mode: ThemeMode): void {
  if (typeof document === 'undefined' || !document.documentElement?.dataset) {
    return;
  }
  if (mode === 'auto') {
    delete document.documentElement.dataset.theme;
  } else {
    document.documentElement.dataset.theme = mode;
  }
}

/** 清理文档根节点残留的 data-theme 属性（应用壳卸载或测试清理时调用） */
export function clearDocumentThemeDataset(): void {
  if (typeof document === 'undefined' || !document.documentElement?.dataset) {
    return;
  }
  delete document.documentElement.dataset.theme;
}

/** 侧边栏引用选择事件最小结构（与 Branches.svelte 公开契约一致） */
export interface SidebarBranchSelectionEvent {
  entry: RefEntry;
  refName: string;
  shortName: string;
  intent: 'BrowseHistory' | 'Checkout';
  source: 'click' | 'double_click' | 'keyboard' | 'context_menu';
}

/** 工具栏分支下拉检出载荷最小结构（与 Branch.svelte 公开契约一致） */
export interface ToolbarBranchCheckoutPayload {
  repoId: string;
  targetRef: string;
  fullRefName: string;
  intent: 'Checkout';
  expectedStateVersion: number;
}

/** 视图导航控制器显式依赖 */
export interface ShellViewNavigationDeps {
  getActiveView: () => ShellActiveView;
  setActiveView: (view: ShellActiveView) => void;
  setNotice: (notice: string | null) => void;
  getHistoryRefName: () => string | null;
  setHistoryRefName: (ref: string | null) => void;
  setSelectedCommitOid: (oid: string | null) => void;
  getRepoRefs: () => RefTreeSnapshot | null;
  loadRefsForActiveRepo: (
    repoId: string,
    expectedGen: number,
    options?: { invalidateHistoryOnRefChange?: boolean },
  ) => Promise<unknown>;
  executeCheckoutRef: (
    ref: string,
    options?: { rethrowError?: boolean; expectedTargetOid?: string | null },
  ) => Promise<BranchOperationResponse | null>;
  getSelectedFilePath: () => string | null;
  setSelectedFilePath: (path: string | null) => void;
  setDiffBasis: (basis: DiffBasis) => void;
  isStagedStatus: (status: FileStatusEntry['indexStatus']) => boolean;
  isUnstagedStatus: (status: FileStatusEntry['worktreeStatus']) => boolean;
  setThemeModeState: (mode: ThemeMode) => void;
}

/** 创建主壳视图与导航控制器 */
export function createShellViewNavigation(deps: ShellViewNavigationDeps) {
  /** 切换至 Working Copy 视图并同步动作勾选态 */
  function switchToWorkingCopyView(): void {
    deps.setActiveView('working_copy');
    deps.setNotice(null);
    actionsStore.setChecked('view.working_copy', true);
  }

  /** 切换至提交历史视图（可选按指定 Git 引用筛选），按需拉取当前仓库引用树 */
  function switchToHistoryView(targetRef?: string | null): void {
    const activeRepoId = repoStore.activeRepoId;
    if (activeRepoId === null) {
      deps.setNotice('请先打开本地仓库再查看提交历史。');
      return;
    }
    deps.setActiveView('history');
    deps.setNotice(null);
    if (targetRef !== undefined && targetRef !== deps.getHistoryRefName()) {
      deps.setHistoryRefName(targetRef);
      deps.setSelectedCommitOid(null);
    }
    actionsStore.setChecked('view.history', true);
    const currentRefs = deps.getRepoRefs();
    if (currentRefs === null || currentRefs.repoId !== activeRepoId) {
      void deps.loadRefsForActiveRepo(activeRepoId, repoStore.selectionGeneration);
    }
  }

  /** 切换至 Stashes 贮藏管理视图（12B.4） */
  function switchToStashesView(): void {
    const activeRepoId = repoStore.activeRepoId;
    if (activeRepoId === null) {
      deps.setNotice('请先打开本地仓库再查看 Stash 列表。');
      return;
    }
    deps.setActiveView('stashes');
    deps.setNotice(null);
    actionsStore.setChecked('view.stashes', true);
  }

  /** 切换至 Bookmarks 书签管理视图 */
  function switchToBookmarksView(): void {
    deps.setActiveView('bookmarks');
    deps.setNotice(null);
  }

  function handleSelectHistoryCommit(entry: CommitSummaryEntry | null): void {
    deps.setSelectedCommitOid(entry?.oid ?? null);
  }

  function handleHistoryRefChange(nextRef: string | null): void {
    deps.setHistoryRefName(nextRef);
    deps.setSelectedCommitOid(null);
  }

  /** 侧边栏分支/远端/标签/分离头单击（intent: 'BrowseHistory'）：仅切换历史浏览目标，绝不改 HEAD */
  function handleSidebarBrowseRef(event: SidebarBranchSelectionEvent): void {
    if (event.intent !== 'BrowseHistory') {
      return;
    }
    // 分离头卡片使用 refName === 'HEAD'，映射到 null（默认 HEAD 提交历史）以复用既有历史视图与 detached 标签投影
    switchToHistoryView(event.refName === 'HEAD' ? null : event.refName);
  }

  /** 侧边栏分支/远端/标签双击或右键「Checkout」（intent: 'Checkout'）：显式调用 repoCheckoutRef（标签强绑定确认时最终解引用目标 OID，W4A-R1-P1-08） */
  function handleSidebarCheckoutRef(event: SidebarBranchSelectionEvent): void {
    if (event.intent !== 'Checkout') {
      return;
    }
    const fullRef =
      event.refName.trim().startsWith('refs/')
        ? event.refName.trim()
        : resolveFullRefNameForEntry(event.entry);
    const isTagCheckout =
      event.entry.kind === 'Tag' || fullRef.startsWith('refs/tags/');
    const expectedTargetOid =
      isTagCheckout && event.entry.targetOid.trim().length > 0
        ? event.entry.targetOid.trim()
        : undefined;
    void deps.executeCheckoutRef(
      fullRef,
      expectedTargetOid !== undefined
        ? { rethrowError: false, expectedTargetOid }
        : { rethrowError: false },
    );
  }

  /** 工具栏 Branch.svelte 下拉切换本地分支回调 */
  async function handleToolbarCheckoutBranch(
    payload: ToolbarBranchCheckoutPayload,
  ): Promise<BranchOperationResponse | null> {
    const targetRef =
      payload.fullRefName.trim().length > 0
        ? payload.fullRefName
        : payload.targetRef;
    return await deps.executeCheckoutRef(targetRef, { rethrowError: true });
  }

  function handleSelectFile(entry: FileStatusEntry | null): void {
    deps.setSelectedFilePath(entry?.repoPath ?? null);
    if (!entry) {
      return;
    }
    const hasStaged = deps.isStagedStatus(entry.indexStatus);
    const hasUnstaged = deps.isUnstagedStatus(entry.worktreeStatus);
    if (hasStaged && !hasUnstaged) {
      deps.setDiffBasis('Staged');
    } else if (hasUnstaged && !hasStaged) {
      deps.setDiffBasis('Unstaged');
    }
  }

  function handleSidebarSelect(item: SidebarSelectionItem): void {
    if (item.id === 'workspace:working_copy') {
      switchToWorkingCopyView();
      return;
    }
    if (item.id === 'workspace:history') {
      switchToHistoryView(null);
      return;
    }
    if (item.id === 'workspace:stashes') {
      switchToStashesView();
      return;
    }
    if (
      item.kind === 'branch' ||
      item.kind === 'remote_branch' ||
      item.kind === 'tag'
    ) {
      const currentRefs =
        repoStore.activeRepoId !== null && deps.getRepoRefs()?.repoId === repoStore.activeRepoId
          ? deps.getRepoRefs()
          : null;
      const targetRef = resolveSidebarItemRefName(item, currentRefs);
      switchToHistoryView(targetRef);
    }
  }

  function setThemeMode(mode: ThemeMode): void {
    deps.setThemeModeState(mode);
    syncDocumentThemeDataset(mode);
  }

  return {
    switchToWorkingCopyView,
    switchToHistoryView,
    switchToStashesView,
    switchToBookmarksView,
    handleSelectHistoryCommit,
    handleHistoryRefChange,
    handleSidebarBrowseRef,
    handleSidebarCheckoutRef,
    handleToolbarCheckoutBranch,
    handleSelectFile,
    handleSidebarSelect,
    setThemeMode,
  };
}
