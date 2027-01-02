import {
  normalizeCommandError,
  pickDirectoryDialog,
  type RepoSnapshot,
} from '$lib/ipc';
import {
  invokeFocusOrOpenRepo,
  invokeOpenRepo,
  invokeRefreshRepoSnapshot,
  isWindowFocusFallbackError,
  shouldConsumeWindowFocusSnapshot,
} from './Toolbar.ipc';
import type { ToolbarProps } from './Toolbar.props';
import {
  TOOLBAR_ACTION_IDS,
  shouldAcceptAsyncRepoSnapshot,
} from './Toolbar.types';

/** 模态确认框打开或仓库处于恢复锁期间一律禁止触发的工作区/分支写动作集合（明确不包含 repo.refresh，R2-P1-07） */
const TOOLBAR_WRITE_BLOCKED_ACTION_IDS: ReadonlySet<string> = new Set([
  'working_copy.stage_all',
  'working_copy.unstage_all',
  'working_copy.toggle_stage_selected',
  'repo.commit',
  'composer.ai_generate',
  'repo.amend_toggle',
  'repo.operation_continue',
  'repo.operation_skip',
  'repo.operation_abort',
  TOOLBAR_ACTION_IDS.NEW_BRANCH,
  TOOLBAR_ACTION_IDS.CHECKOUT_BRANCH,
  TOOLBAR_ACTION_IDS.STASH_SAVE,
  TOOLBAR_ACTION_IDS.UNDO,
]);

/** 模态对话框（含撤销预览）打开期间严禁触发的创建新模态框或切换视图上下文动作集合（W1B-R1-P0-01） */
const TOOLBAR_MODAL_BLOCKED_CONTEXT_ACTION_IDS: ReadonlySet<string> = new Set([
  TOOLBAR_ACTION_IDS.OPEN_QUICKLY,
  'file.clone_repo',
  'app.settings',
  'window.bookmarks',
  'view.working_copy',
  'view.history',
  'view.stashes',
]);

/** 撤销预览打开期间额外禁止切换仓库的动作集合（W1B-R1-P0-01） */
const TOOLBAR_UNDO_PREVIEW_BLOCKED_ACTION_IDS: ReadonlySet<string> = new Set([
  TOOLBAR_ACTION_IDS.OPEN_REPO,
]);

/** 受恢复锁与工作副本危险确认模态阻断的远端同步动作集合（R3-P1-05） */
const TOOLBAR_SYNC_ACTION_IDS: ReadonlySet<string> = new Set([
  TOOLBAR_ACTION_IDS.FETCH,
  TOOLBAR_ACTION_IDS.PULL,
  TOOLBAR_ACTION_IDS.PUSH,
]);

/** 宿主级附加能力守卫：将 Pull 冲突/Detached、Push/NewBranch Unborn 及模态/恢复锁禁写同步至按钮、菜单与快捷键（R2-P1-07 / R3-P1-05） */
export function isToolbarActionAllowedByHost(
  actionId: string,
  params: {
    snapshot: RepoSnapshot | null;
    canFetch?: boolean;
    canPull?: boolean;
    canPush?: boolean;
    canNewBranch?: boolean;
    canCheckoutBranch?: boolean;
    canUndo?: boolean;
    isUndoPreviewOpen?: boolean;
    isModalOpen?: boolean;
    needsRecovery?: boolean;
    allowFetchDuringRecovery?: boolean;
    isWorkingCopyWriteBlocked?: boolean;
    isSyncWriteBlocked?: boolean;
  },
): boolean {
  const { snapshot } = params;
  // 恢复期间始终保留手动 Refresh 能力
  if (actionId === TOOLBAR_ACTION_IDS.REFRESH) {
    return true;
  }
  // 模态打开期间禁止触发会创建下层模态框或切换视图的动作；撤销预览打开期间同时禁止 file.open_repo 切仓，防止焦点劫持（W1B-R1-P0-01）
  const modalActive =
    params.isModalOpen === true || params.isUndoPreviewOpen === true;
  if (modalActive && TOOLBAR_MODAL_BLOCKED_CONTEXT_ACTION_IDS.has(actionId)) {
    return false;
  }
  if (
    params.isUndoPreviewOpen === true &&
    TOOLBAR_UNDO_PREVIEW_BLOCKED_ACTION_IDS.has(actionId)
  ) {
    return false;
  }
  const writeBlocked =
    params.isWorkingCopyWriteBlocked === true ||
    params.isModalOpen === true ||
    params.needsRecovery === true;
  const syncBlocked =
    params.isSyncWriteBlocked !== undefined
      ? params.isSyncWriteBlocked === true || params.needsRecovery === true
      : writeBlocked;
  // W3B-R1-P1-05：强推远端不确定态恢复锁下允许只读 Fetch 核验远端，前提是无模态阻断且外层 canFetch 允许
  if (
    actionId === TOOLBAR_ACTION_IDS.FETCH &&
    params.allowFetchDuringRecovery === true &&
    params.needsRecovery === true &&
    params.isModalOpen !== true &&
    params.canFetch !== false
  ) {
    return true;
  }
  if (syncBlocked && TOOLBAR_SYNC_ACTION_IDS.has(actionId)) {
    return false;
  }
  if (writeBlocked && TOOLBAR_WRITE_BLOCKED_ACTION_IDS.has(actionId)) {
    return false;
  }
  if (actionId === TOOLBAR_ACTION_IDS.FETCH) {
    return params.canFetch !== false;
  }
  if (actionId === TOOLBAR_ACTION_IDS.PULL) {
    if (params.canPull === false) {
      return false;
    }
    if (
      snapshot !== null &&
      (snapshot.operationKind !== 'None' ||
        snapshot.conflictCount > 0 ||
        snapshot.headKind === 'Detached')
    ) {
      return false;
    }
    return true;
  }
  if (actionId === TOOLBAR_ACTION_IDS.PUSH) {
    if (params.canPush === false) {
      return false;
    }
    if (
      snapshot !== null &&
      (snapshot.headKind === 'Unborn' ||
        snapshot.headKind === 'Detached' ||
        snapshot.headOid === null)
    ) {
      return false;
    }
    return true;
  }
  if (actionId === TOOLBAR_ACTION_IDS.NEW_BRANCH) {
    if (params.canNewBranch === false) {
      return false;
    }
    if (
      snapshot !== null &&
      snapshot.headKind === 'Unborn' &&
      !snapshot.allowedActions.canCreateBranchAtHead
    ) {
      return false;
    }
    return true;
  }
  if (actionId === TOOLBAR_ACTION_IDS.CHECKOUT_BRANCH) {
    return params.canCheckoutBranch !== false;
  }
  if (actionId === TOOLBAR_ACTION_IDS.UNDO) {
    return params.canUndo === true;
  }
  return true;
}

/** Unborn / Detached HEAD 时交由 Push.svelte 自身输出明确原因文案，避免被笼统的 canPush=false 提前覆盖（P2-04） */
export function resolvePushCanOverrideForChild(
  canPush: boolean | undefined,
  snapshot: RepoSnapshot | null,
): boolean | undefined {
  if (
    canPush === false &&
    snapshot !== null &&
    (snapshot.headKind === 'Unborn' ||
      snapshot.headKind === 'Detached' ||
      snapshot.headOid === null)
  ) {
    return undefined;
  }
  return canPush;
}

/** 校验指定 repoId 是否已归属于当前窗口之外的其他窗口（用于降级路径防跨窗错配） */
export function isRepoOwnedByOtherWindow(
  repoId: string,
  openWindowsByRepoId: Readonly<Record<string, string>> | undefined,
  windowLabel: string | null | undefined,
): boolean {
  if (!openWindowsByRepoId) {
    return false;
  }
  const owner = openWindowsByRepoId[repoId];
  if (typeof owner !== 'string' || owner.trim().length === 0) {
    return false;
  }
  const normalizedCurrent =
    typeof windowLabel === 'string' && windowLabel.trim().length > 0
      ? windowLabel.trim()
      : 'main';
  return owner.trim() !== normalizedCurrent;
}

/**
 * 执行工具栏打开仓库流程：
 * - 保留合法前导/尾随空格路径原文（11A P1-10）；
 * - 默认路径优先走 windowFocusOrOpenRepo 做窗口归属判定，仅在 M1.0 历史测试桩回退 repo_open；
 * - 异步返回后严格校验销毁状态、仓库切换代次与跨窗归属。
 */
export async function executeToolbarOpenRepo(params: {
  getSnapshot(): RepoSnapshot | null;
  getRepoGeneration(): number;
  isDisposed(): boolean;
  getWindowLabel(): string | null | undefined;
  getOpenWindowsByRepoId(): Readonly<Record<string, string>> | undefined;
  getRepoPathDraft(): string;
  setRepoPathDraft(next: string): void;
  setRepoPathPromptOpen(open: boolean): void;
  getDefaultRepoPath(): string;
  nextRequestSeq(): number;
  onOpenRepo?: ToolbarProps['onOpenRepo'];
  onWindowFocusRepoResult?: ToolbarProps['onWindowFocusRepoResult'];
  onSnapshotUpdated?: ToolbarProps['onSnapshotUpdated'];
}): Promise<void> {
  const capturedGeneration = params.getRepoGeneration();
  const repoPathDraft = params.getRepoPathDraft();
  const defaultRepoPath = params.getDefaultRepoPath();
  const hasDraftInput = repoPathDraft.trim().length > 0;
  const hasDefaultInput = defaultRepoPath.trim().length > 0;
  // 保留合法前导/尾随空格路径原文（11A P1-10），仅用 trim 判空
  const candidatePath = hasDraftInput
    ? repoPathDraft
    : hasDefaultInput
      ? defaultRepoPath
      : '';

  if (params.onOpenRepo) {
    const result = await params.onOpenRepo(hasDraftInput ? repoPathDraft : undefined);
    if (
      !params.isDisposed() &&
      result &&
      params.getRepoGeneration() === capturedGeneration &&
      !isRepoOwnedByOtherWindow(
        result.repoId,
        params.getOpenWindowsByRepoId(),
        params.getWindowLabel(),
      )
    ) {
      params.onSnapshotUpdated?.(result);
    }
    if (!params.isDisposed()) {
      params.setRepoPathPromptOpen(false);
      if (hasDraftInput) {
        params.setRepoPathDraft('');
      }
    }
    return;
  }

  let resolvedPath = candidatePath;
  if (resolvedPath.length === 0) {
    const picked = await pickDirectoryDialog({
      title: '打开本地 Git 仓库',
      prompt: '打开',
      defaultPath: params.getSnapshot()?.worktreePath ?? null,
      canCreateDirectories: false,
    });
    if (params.isDisposed()) {
      return;
    }
    if (picked.status === 'cancelled') {
      return;
    }
    if (picked.status === 'unsupported') {
      params.setRepoPathPromptOpen(true);
      return;
    }
    resolvedPath = picked.path;
  }

  const rawWindowLabel = params.getWindowLabel();
  const normalizedWindowLabel =
    typeof rawWindowLabel === 'string' && rawWindowLabel.trim().length > 0
      ? rawWindowLabel.trim()
      : 'main';
  const requestId = `toolbar-open-${Date.now()}-${params.nextRequestSeq()}`;

  // 5.3 节修复：普通打开入口优先经 windowFocusOrOpenRepo 检查目标窗口归属，已归属他窗时仅聚焦原窗绝不串仓
  try {
    const response = await invokeFocusOrOpenRepo({
      path: resolvedPath,
      preferredWindowLabel: params.getSnapshot() === null ? normalizedWindowLabel : null,
      requestId,
    });
    if (params.isDisposed()) {
      return;
    }
    params.setRepoPathPromptOpen(false);
    params.setRepoPathDraft('');
    if (params.onWindowFocusRepoResult) {
      // 当上层显式接管 WindowFocusResponse 时，由上层统一完成归属判定、提示与快照消费，避免重复触发 onSnapshotUpdated
      params.onWindowFocusRepoResult(response);
    } else if (
      params.getRepoGeneration() === capturedGeneration &&
      shouldConsumeWindowFocusSnapshot(response, normalizedWindowLabel) &&
      response.snapshot !== null
    ) {
      params.onSnapshotUpdated?.(response.snapshot);
    }
    return;
  } catch (focusErr) {
    const normalizedErr = normalizeCommandError(focusErr);
    if (!isWindowFocusFallbackError(normalizedErr)) {
      throw normalizedErr;
    }
  }

  // 仅在未实现 window_focus_or_open_repo 的 M1.0 历史测试桩环境回退至 repo_open，并仍校验外部窗口归属防串仓
  const opened = await invokeOpenRepo(resolvedPath);
  if (params.isDisposed() || params.getRepoGeneration() !== capturedGeneration) {
    return;
  }
  params.setRepoPathPromptOpen(false);
  params.setRepoPathDraft('');
  if (
    !isRepoOwnedByOtherWindow(
      opened.repoId,
      params.getOpenWindowsByRepoId(),
      params.getWindowLabel(),
    )
  ) {
    params.onSnapshotUpdated?.(opened);
  }
}

/** 执行工具栏手动刷新并校验返回快照是否仍归属当前活动仓库与代数，防止 A 仓迟到结果污染 B 仓 */
export async function executeToolbarRefreshRepo(params: {
  getSnapshot(): RepoSnapshot | null;
  getRepoGeneration(): number;
  isDisposed(): boolean;
  onRefreshRepo?: ToolbarProps['onRefreshRepo'];
  onSnapshotUpdated?: ToolbarProps['onSnapshotUpdated'];
}): Promise<void> {
  const currentSnapshot = params.getSnapshot();
  const targetRepoId = currentSnapshot?.repoId ?? null;
  if (targetRepoId === null) {
    return;
  }
  const capturedGeneration = params.getRepoGeneration();
  const capturedStateVersion = currentSnapshot?.stateVersion ?? 0;

  const refreshed = params.onRefreshRepo
    ? await params.onRefreshRepo(targetRepoId)
    : await invokeRefreshRepoSnapshot(targetRepoId);
  if (!refreshed) {
    return;
  }

  if (
    !shouldAcceptAsyncRepoSnapshot({
      requestedRepoId: targetRepoId,
      currentRepoId: params.getSnapshot()?.repoId ?? null,
      capturedGeneration,
      currentGeneration: params.getRepoGeneration(),
      capturedStateVersion,
      receivedSnapshot: refreshed,
      disposed: params.isDisposed(),
    })
  ) {
    return;
  }

  params.onSnapshotUpdated?.(refreshed);
}
