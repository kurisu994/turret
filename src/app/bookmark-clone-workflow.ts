// 书签 views / OpenQuickly / 外部窗口映射与 Clone 仓库全流程协同（R1-P2-02 / R1-P2-03 / 11D.1）。
import {
  getIpcTransportAdapter,
  isTauriRuntime,
  normalizeCommandError,
  type BookmarkStoreSnapshot,
  type CommandError,
  type InitRepoResponse,
  type RepoSnapshot,
  type WindowFocusResponse,
} from '$lib/ipc';
import {
  bookmarksList,
  bookmarksMutate,
  windowFocusOrOpenRepo,
  type RepoIdentityUpdateResponse,
} from '$lib/ipc_m11';
import { repoStore } from '$stores/repo.svelte';
import type {
  BranchOutcomeCategory,
  ShellNoticeInput,
  ShellNoticeLevel,
  ShellNoticePayload,
} from './branch-operation-feedback';
import type { ShellActiveView } from './shell-constants';
import {
  applyWindowFocusToExternalRegistry,
  pruneExternalRegistryWithBookmarks,
  removeRepoFromExternalWindowRegistry,
  removeWindowFromExternalWindowRegistry,
  type ExternalOpenWindowRegistry,
} from './window-registry';

/** 构造显式语义分级的结构化主壳通知，严禁依赖纯文本关键词猜测导致默认分支名/路径触发误判（P2-10 / P2-12） */
function buildShellNotice(
  level: ShellNoticeLevel,
  message: string,
  category?: BranchOutcomeCategory,
  options?: {
    title?: string | null;
    nextStep?: string | null;
    errorCode?: CommandError['code'] | null;
  },
): ShellNoticePayload {
  return {
    level,
    title: options?.title ?? null,
    message,
    nextStep: options?.nextStep ?? null,
    ...(category !== undefined ? { category } : {}),
    ...(options?.errorCode !== undefined ? { errorCode: options.errorCode } : {}),
  };
}

/** 触发 Clone 入口的上下文载荷（与 Bookmarks.svelte 公开契约结构一致） */
export interface BookmarkCloneRequest {
  folderId: string | null;
  suggestedTargetPath: string | null;
}

/** 书签面板打开或聚焦结果（与 Bookmarks.svelte 公开契约结构一致） */
export interface BookmarkOpenRepoResult {
  ok: boolean;
  response: WindowFocusResponse | null;
  focusedExistingWindow: boolean;
  openedNewWindow: boolean;
  reservedConcurrent: boolean;
  initializedDefaultBranch?: string | null;
  initBookmarkError?: CommandError | null;
  error: CommandError | null;
}

/** Open Quickly 打开或聚焦结果（与 OpenQuickly.svelte 公开契约结构一致） */
export interface OpenQuicklyRepoResult {
  ok: boolean;
  candidate: { repoId: string | null };
  response: WindowFocusResponse | null;
  focusedExistingWindow: boolean;
  openedNewWindow: boolean;
  reservedConcurrent: boolean;
  error: CommandError | null;
}

/** 原生关闭前协调在途 Clone 的句柄（与 CloneDialog.svelte 公开契约结构一致） */
export interface CloneCloseCoordinator {
  isActive(): boolean;
  cancelAndWaitForTerminal(): Promise<{
    status: 'idle' | 'running' | 'cancelling' | 'completed' | 'failed' | 'cancelled';
    cleanupStatus: 'NotNeeded' | 'Cleaned' | 'RetainedUncertain' | 'CleanupFailed' | null;
    retainedTempPath: string | null;
  }>;
}

/** 书签/Clone 流程显式依赖 */
export interface BookmarkCloneWorkflowDeps {
  isShellMounted: () => boolean;
  getWindowLabel: () => string;
  getActiveView: () => ShellActiveView;
  getExternalOpenWindowRegistry: () => ExternalOpenWindowRegistry;
  setExternalOpenWindowRegistry: (next: ExternalOpenWindowRegistry) => void;
  setBookmarksSnapshot: (next: BookmarkStoreSnapshot | null) => void;
  setExternalBookmarksSnapshot: (next: BookmarkStoreSnapshot | null) => void;
  getOpenQuicklyGeneration: () => number;
  setOpenQuicklyGeneration: (next: number) => void;
  setOpenQuicklyOpen: (open: boolean) => void;
  getPendingCloneRequest: () => BookmarkCloneRequest | null;
  setPendingCloneRequest: (next: BookmarkCloneRequest | null) => void;
  getActiveCloneCloseCoordinator: () => CloneCloseCoordinator | null;
  setActiveCloneCloseCoordinator: (next: CloneCloseCoordinator | null) => void;
  setNotice: (notice: ShellNoticeInput) => void;
  sanitizeToolbarError: (error: CommandError) => CommandError;
  nextOperationId: (prefix: string) => string;
  deriveDefaultBookmarkName: (worktreePath: string) => string;
  switchToWorkingCopyView: () => void;
  handleIncomingSnapshot: (
    snapshot: RepoSnapshot,
    options?: { verifiedCurrentWindowOwner?: boolean },
  ) => void;
  getActiveRepoLabel: () => string | null;
  /** 当前是否存在已打开的模态对话框（打开期间阻断再次创建 OpenQuickly/Clone 下层模态，W1B-R1-P0-01） */
  isModalOpen?: () => boolean;
}

/** 创建书签与 Clone 仓库工作流控制器 */
export function createBookmarkCloneWorkflow(deps: BookmarkCloneWorkflowDeps) {
  let cloneBookmarksRefreshSeq = 0;

  /** 打开 Open Quickly 快速切换仓库模态面板（递增会话代次以隔离旧关闭/打开回调，R1-P2-02；执行前二次检查模态互斥，W1B-R1-P0-01） */
  function openOpenQuicklyPanel(): void {
    if (deps.isModalOpen?.() === true) {
      return;
    }
    deps.setOpenQuicklyGeneration(deps.getOpenQuicklyGeneration() + 1);
    deps.setOpenQuicklyOpen(true);
  }

  /** 关闭 Open Quickly 快速切换仓库模态面板（校验会话代次，避免迟到旧回调误关新打开面板，R1-P2-02） */
  function closeOpenQuicklyPanel(expectedGeneration?: number): void {
    if (
      expectedGeneration !== undefined &&
      expectedGeneration !== deps.getOpenQuicklyGeneration()
    ) {
      return;
    }
    deps.setOpenQuicklyGeneration(deps.getOpenQuicklyGeneration() + 1);
    deps.setOpenQuicklyOpen(false);
  }

  /** 将最新权威书签快照同步至主壳并清理外部窗口映射中已明确不可访问的陈旧记录（R1-P2-03） */
  function handleBookmarksSnapshotUpdated(nextSnapshot: BookmarkStoreSnapshot): void {
    deps.setBookmarksSnapshot(nextSnapshot);
    deps.setExternalOpenWindowRegistry(
      pruneExternalRegistryWithBookmarks(
        deps.getExternalOpenWindowRegistry(),
        nextSnapshot,
      ),
    );
  }

  /** 记录后端返回的其他窗口仓库打开态映射（严格排除 ReservedConcurrent，并按窗口标签淘汰旧仓映射，R1-P2-03） */
  function recordWindowFocusMapping(response: WindowFocusResponse): void {
    deps.setExternalOpenWindowRegistry(
      applyWindowFocusToExternalRegistry(
        deps.getExternalOpenWindowRegistry(),
        response,
        deps.getWindowLabel(),
      ),
    );
  }

  /** 统一消费 OpenQuickly / Bookmarks / Toolbar 普通打开返回的聚焦/开窗结果：绝不串仓，仅当前窗归属且非并发保留位时切换快照 */
  function applyWindowFocusRepoResult(
    response: WindowFocusResponse,
    flags: {
      focusedExistingWindow: boolean;
      openedNewWindow: boolean;
      reservedConcurrent: boolean;
      initializedDefaultBranch?: string | null;
      initBookmarkError?: CommandError | null;
    },
  ): void {
    recordWindowFocusMapping(response);
    const initBranch =
      typeof flags.initializedDefaultBranch === 'string' &&
      flags.initializedDefaultBranch.trim().length > 0
        ? flags.initializedDefaultBranch.trim()
        : null;
    const initBookmarkError =
      flags.initBookmarkError !== undefined && flags.initBookmarkError !== null
        ? deps.sanitizeToolbarError(flags.initBookmarkError)
        : null;

    const buildInitOpenNotice = (openDesc: string): ShellNoticePayload => {
      if (initBookmarkError !== null) {
        return buildShellNotice(
          'warning',
          `已初始化本地仓库（默认分支 ${initBranch}）${openDesc}：${response.canonicalWorktreePath}，但添加到书签失败 [${initBookmarkError.code}]：${initBookmarkError.message}`,
          'partial',
          {
            errorCode: initBookmarkError.code,
            nextStep: '仓库已初始化并打开，请检查书签分组或稍后手动添加至书签。',
          },
        );
      }
      return buildShellNotice(
        'success',
        `已初始化本地仓库（默认分支 ${initBranch}）${openDesc}：${response.canonicalWorktreePath}`,
        'success',
      );
    };

    if (flags.reservedConcurrent || response.outcome === 'ReservedConcurrent') {
      deps.setNotice(
        initBranch !== null && initBookmarkError !== null
          ? buildShellNotice(
              'warning',
              `已初始化本地仓库（默认分支 ${initBranch}），仓库正在窗口 ${response.windowLabel} 打开中，但添加到书签失败 [${initBookmarkError.code}]：${initBookmarkError.message}`,
              'partial',
              {
                errorCode: initBookmarkError.code,
                nextStep: '请待窗口打开后检查书签分组或手动添加书签。',
              },
            )
          : buildShellNotice(
              'info',
              initBranch !== null
                ? `已初始化本地仓库（默认分支 ${initBranch}），仓库正在窗口 ${response.windowLabel} 打开中，请稍候。`
                : `仓库正在窗口 ${response.windowLabel} 打开中，请稍候。`,
            ),
      );
      return;
    }

    if (flags.focusedExistingWindow || response.outcome === 'FocusedExisting') {
      if (response.windowLabel.trim() === deps.getWindowLabel()) {
        if (repoStore.activeRepoId !== response.repoId && response.snapshot !== null) {
          deps.handleIncomingSnapshot(response.snapshot, { verifiedCurrentWindowOwner: true });
        }
        if (deps.getActiveView() === 'bookmarks') {
          deps.switchToWorkingCopyView();
        }
        deps.setNotice(
          initBranch !== null
            ? buildInitOpenNotice('并在当前窗口打开')
            : buildShellNotice(
                'info',
                `当前窗口已打开该仓库：${response.canonicalWorktreePath}`,
              ),
        );
      } else {
        deps.setNotice(
          initBranch !== null
            ? buildInitOpenNotice(`并聚焦已有窗口 ${response.windowLabel}`)
            : buildShellNotice(
                'info',
                `已聚焦已有仓库窗口 ${response.windowLabel}：${response.canonicalWorktreePath}`,
              ),
        );
      }
      return;
    }

    if (
      response.windowLabel.trim() === deps.getWindowLabel() &&
      response.snapshot !== null
    ) {
      deps.handleIncomingSnapshot(response.snapshot, { verifiedCurrentWindowOwner: true });
      deps.switchToWorkingCopyView();
      if (initBranch !== null) {
        deps.setNotice(buildInitOpenNotice('并在当前窗口打开'));
      }
      return;
    }

    if (flags.openedNewWindow || response.outcome === 'OpenedNew') {
      deps.setNotice(
        initBranch !== null
          ? buildInitOpenNotice(`并在窗口 ${response.windowLabel} 打开`)
          : buildShellNotice(
              'info',
              `已在窗口 ${response.windowLabel} 打开仓库：${response.canonicalWorktreePath}`,
            ),
      );
    }
  }

  /** Toolbar 普通打开入口经 windowFocusOrOpenRepo 返回后的统一归属处理（5.3 节修复） */
  function handleToolbarWindowFocusResult(response: WindowFocusResponse): void {
    applyWindowFocusRepoResult(response, {
      focusedExistingWindow: response.outcome === 'FocusedExisting',
      openedNewWindow: response.outcome === 'OpenedNew',
      reservedConcurrent: response.outcome === 'ReservedConcurrent',
    });
  }

  /** OpenQuickly 选中并完成 windowFocusOrOpenRepo 后的主壳回调（按打开代次隔离旧回调并清理失败映射） */
  function handleOpenQuicklyRepoResult(
    result: OpenQuicklyRepoResult,
    expectedGeneration?: number,
  ): void {
    if (
      expectedGeneration !== undefined &&
      expectedGeneration !== deps.getOpenQuicklyGeneration()
    ) {
      return;
    }
    if (!result.ok || result.response === null) {
      // 打开失败时若候选曾记录在外部窗口映射且非当前窗口仓，同步清理失效的「已打开」标记（R1-P2-03）
      const failedRepoId = result.candidate.repoId?.trim() ?? '';
      if (failedRepoId.length > 0 && failedRepoId !== repoStore.activeRepoId) {
        deps.setExternalOpenWindowRegistry(
          removeRepoFromExternalWindowRegistry(
            deps.getExternalOpenWindowRegistry(),
            failedRepoId,
          ),
        );
      }
      return;
    }
    applyWindowFocusRepoResult(result.response, {
      focusedExistingWindow: result.focusedExistingWindow,
      openedNewWindow: result.openedNewWindow,
      reservedConcurrent: result.reservedConcurrent,
    });
  }

  /** Bookmarks 面板打开或聚焦仓库完成后的主壳回调（R1-P2-03：失败或保留位绝不计入已打开集合；透传部分失败书签错误，P2-12） */
  function handleBookmarksOpenRepoResult(result: BookmarkOpenRepoResult): void {
    if (!result.ok || result.response === null) {
      return;
    }
    applyWindowFocusRepoResult(result.response, {
      focusedExistingWindow: result.focusedExistingWindow,
      openedNewWindow: result.openedNewWindow,
      reservedConcurrent: result.reservedConcurrent,
      initializedDefaultBranch: result.initializedDefaultBranch,
      initBookmarkError: result.initBookmarkError ?? null,
    });
  }

  /** Bookmarks 面板初始化新本地仓库完成后的回调（支持区分纯成功与添加书签失败的部分成功，P2-12） */
  function handleBookmarksRepoInitialized(
    response: InitRepoResponse,
    meta?: { bookmarkAdded?: boolean; bookmarkError?: CommandError | null },
  ): void {
    const bookmarkErr =
      meta?.bookmarkError !== undefined && meta.bookmarkError !== null
        ? deps.sanitizeToolbarError(meta.bookmarkError)
        : null;
    if (bookmarkErr !== null) {
      deps.setNotice(
        buildShellNotice(
          'warning',
          `已初始化本地仓库：${response.worktreePath}（默认分支 ${response.defaultBranch}），但添加到书签失败 [${bookmarkErr.code}]：${bookmarkErr.message}`,
          'partial',
          {
            errorCode: bookmarkErr.code,
            nextStep: '仓库已创建，请检查书签分组或稍后手动添加至书签。',
          },
        ),
      );
      return;
    }
    deps.setNotice(
      buildShellNotice(
        'success',
        `已初始化本地仓库：${response.worktreePath}（默认分支 ${response.defaultBranch}）`,
        'success',
      ),
    );
  }

  /** Bookmarks 面板或原生菜单 / 快捷键触发 Clone 仓库入口时的统一回调（进行中或已有模态打开时不重复覆盖/叠加，W1B-R1-P0-01） */
  function handleBookmarksRequestClone(request: BookmarkCloneRequest): void {
    if (deps.isModalOpen?.() === true) {
      return;
    }
    if (deps.getActiveCloneCloseCoordinator()?.isActive()) {
      return;
    }
    if (deps.getPendingCloneRequest() !== null) {
      return;
    }
    deps.setPendingCloneRequest(request);
    deps.setNotice(null);
  }

  /** 原生菜单 File → Clone Repository 与双端快捷键（Cmd+Shift+N / Ctrl+Shift+N）统一入口 */
  function openCloneDialogFromAction(): void {
    handleBookmarksRequestClone({
      folderId: null,
      suggestedTargetPath: null,
    });
  }

  /** 原生窗口关闭前协调在途 Clone：自动发起取消并等待终态；若产生需人工核查的保留路径则中止关窗 */
  async function coordinateInFlightCloneBeforeWindowClose(): Promise<boolean> {
    const coordinator = deps.getActiveCloneCloseCoordinator();
    if (coordinator === null || !coordinator.isActive()) {
      return true;
    }
    const waitResult = await coordinator.cancelAndWaitForTerminal();
    if (
      waitResult.cleanupStatus === 'RetainedUncertain' ||
      waitResult.cleanupStatus === 'CleanupFailed'
    ) {
      deps.setNotice(
        buildShellNotice(
          'warning',
          waitResult.retainedTempPath !== null
            ? `克隆已取消，但临时目录保留在 ${waitResult.retainedTempPath}，已暂缓关闭窗口以便核查。`
            : '克隆已取消，但临时目录清理状态需人工核查，已暂缓关闭窗口。',
          'cancelled',
        ),
      );
      return false;
    }
    return true;
  }

  /** 关闭 CloneDialog（取消或关闭时仅清理请求状态，保留当前 Bookmarks 视图与焦点，绝不打开仓库） */
  function handleCloneDialogClose(): void {
    deps.setPendingCloneRequest(null);
  }

  /**
   * CloneDialog 克隆成功回调：
   * - 关闭对话框；
   * - 优先复核打开目标路径返回的规范 repoId 与交付 repoId 严格一致，拒绝身份漂移的错位仓库；
   * - 仅在身份匹配后应用窗口结果，按需登记分组书签（失败明确提示而非静默吞错）并按单调序号刷新权威书签列表。
   */
  async function handleCloneDialogCloned(result: {
    repoId: string;
    worktreePath: string;
    folderId: string | null;
  }): Promise<void> {
    deps.setPendingCloneRequest(null);

    const worktreePath = result.worktreePath;
    if (worktreePath.trim().length === 0) {
      return;
    }

    const canDispatchIpc =
      isTauriRuntime() || getIpcTransportAdapter() !== null;
    if (!canDispatchIpc) {
      deps.setNotice(
        buildShellNotice('success', `已完成仓库克隆：${worktreePath}`, 'success'),
      );
      return;
    }

    const targetFolderId =
      typeof result.folderId === 'string' && result.folderId.trim().length > 0
        ? result.folderId.trim()
        : null;
    const myRefreshSeq = ++cloneBookmarksRefreshSeq;

    // 1. 先按交付路径执行打开/聚焦，保持 requestId 纯净语义，由后端已登记的物理交付上下文在原生开窗副作用前核验身份，同时保留前端兜底防线
    let openedResponse: WindowFocusResponse | null = null;
    try {
      const response = await windowFocusOrOpenRepo({
        path: worktreePath,
        preferredWindowLabel:
          repoStore.snapshot === null ? deps.getWindowLabel() : null,
        requestId: deps.nextOperationId('clone-open'),
      });
      if (!deps.isShellMounted()) {
        return;
      }
      if (response.repoId !== result.repoId) {
        deps.setNotice(
          buildShellNotice(
            'error',
            `克隆已完成（预期仓库 ${result.repoId}），但目标路径打开时返回了不同仓库（${response.repoId}），已中止自动打开与书签分组登记以防误操作。`,
            'error',
          ),
        );
        return;
      }
      // RES-R1-P1-02：仅在实际打开或聚焦提交成功时登记书签分组；ReservedConcurrent 不得提前写入书签分组
      if (
        response.outcome === 'OpenedNew' ||
        response.outcome === 'FocusedExisting'
      ) {
        openedResponse = response;
      }
      applyWindowFocusRepoResult(response, {
        focusedExistingWindow: response.outcome === 'FocusedExisting',
        openedNewWindow: response.outcome === 'OpenedNew',
        reservedConcurrent: response.outcome === 'ReservedConcurrent',
      });
    } catch (err) {
      if (!deps.isShellMounted()) {
        return;
      }
      const normalized = deps.sanitizeToolbarError(normalizeCommandError(err));
      const detailRecord =
        normalized.details !== null && typeof normalized.details === 'object'
          ? normalized.details
          : null;
      const driftReason =
        detailRecord !== null ? Reflect.get(detailRecord, 'reason') : null;
      const actualRepoId =
        detailRecord !== null ? Reflect.get(detailRecord, 'actualRepoId') : null;
      const physicalIdentityDrifted =
        detailRecord !== null
          ? Reflect.get(detailRecord, 'physicalIdentityDrifted') === true
          : false;
      if (driftReason === 'clone_delivery_repo_id_mismatch') {
        const actualLabel =
          typeof actualRepoId === 'string' && actualRepoId.length > 0
            ? actualRepoId
            : '未知仓库';
        deps.setNotice(
          buildShellNotice(
            'error',
            physicalIdentityDrifted && actualLabel === result.repoId
              ? `克隆已完成（预期仓库 ${result.repoId}），但开窗前检测到目标路径底层物理目录已发生替换漂移（${actualLabel}），已中止原生开窗与书签分组登记以防误操作。`
              : `克隆已完成（预期仓库 ${result.repoId}），但开窗前检测到目标路径已漂移为不同仓库（${actualLabel}），已中止原生开窗与书签分组登记以防误操作。`,
            'error',
          ),
        );
        return;
      }
      deps.setNotice(
        buildShellNotice(
          'error',
          `克隆已完成，但打开仓库失败 [${normalized.code}]：${normalized.message}`,
          'error',
        ),
      );
    }

    // 2. 后端 Completed 帧发出前已完成最近仓库登记；此处仅在身份确认未漂移时按需保存书签分组并刷新权威书签快照
    let updatedBookmarks: BookmarkStoreSnapshot | null = null;
    let folderSaveErrorMessage: string | null = null;
    if (openedResponse !== null && targetFolderId !== null) {
      try {
        updatedBookmarks = await bookmarksMutate({
          kind: 'addBookmark',
          name: deps.deriveDefaultBookmarkName(worktreePath),
          worktreePath,
          folderId: targetFolderId,
        });
      } catch (err) {
        const normalized = deps.sanitizeToolbarError(normalizeCommandError(err));
        folderSaveErrorMessage = `克隆已完成，但保存到指定书签分组失败 [${normalized.code}]：${normalized.message}`;
      }
    }
    if (updatedBookmarks === null) {
      try {
        updatedBookmarks = await bookmarksList();
      } catch {
        // 列表刷新失败时不覆盖已有打开状态
      }
    }
    if (!deps.isShellMounted()) {
      return;
    }
    if (updatedBookmarks !== null && myRefreshSeq === cloneBookmarksRefreshSeq) {
      handleBookmarksSnapshotUpdated(updatedBookmarks);
      deps.setExternalBookmarksSnapshot(updatedBookmarks);
    }
    if (folderSaveErrorMessage !== null) {
      deps.setNotice(buildShellNotice('error', folderSaveErrorMessage, 'error'));
    }
  }

  /** 解析并返回当前外部窗口关闭映射清理函数（供生命周期事件订阅复用） */
  function handleWindowClosedLabel(closedLabel: string): void {
    deps.setExternalOpenWindowRegistry(
      removeWindowFromExternalWindowRegistry(
        deps.getExternalOpenWindowRegistry(),
        closedLabel,
      ),
    );
  }

  /** 清除指定仓库在外部打开窗口映射中的陈旧记录 */
  function handleRepoClosedId(closedRepoId: string): void {
    deps.setExternalOpenWindowRegistry(
      removeRepoFromExternalWindowRegistry(
        deps.getExternalOpenWindowRegistry(),
        closedRepoId,
      ),
    );
  }

  /** 读取当前仓库身份展示名（供仓库身份相关回调复用） */
  function currentActiveRepoLabel(): string | null {
    return deps.getActiveRepoLabel();
  }

  /** 单仓身份配置保存回调：仅展示轻量状态提示，绝不修改书签、布局或干扰 Working Copy 状态 */
  function handleRepoIdentitySaved(response: RepoIdentityUpdateResponse): void {
    if (
      repoStore.activeRepoId === null ||
      response.repoId !== repoStore.activeRepoId
    ) {
      return;
    }
    if (response.allSucceeded) {
      const label = currentActiveRepoLabel() ?? response.repoId;
      deps.setNotice(
        buildShellNotice(
          'success',
          `已保存仓库「${label}」的本地 Git 身份配置。`,
          'success',
        ),
      );
      return;
    }
    const failedKeys = response.results
      .filter((item) => !item.succeeded)
      .map((item) => item.gitConfigKey);
    deps.setNotice(
      buildShellNotice(
        'warning',
        failedKeys.length > 0
          ? `仓库本地身份配置部分保存失败（${failedKeys.join('、')}），请查看设置面板逐项结果。`
          : '仓库本地身份配置存在部分失败项，请查看设置面板逐项结果。',
        'partial',
      ),
    );
  }

  return {
    openOpenQuicklyPanel,
    closeOpenQuicklyPanel,
    handleBookmarksSnapshotUpdated,
    recordWindowFocusMapping,
    applyWindowFocusRepoResult,
    handleToolbarWindowFocusResult,
    handleOpenQuicklyRepoResult,
    handleBookmarksOpenRepoResult,
    handleBookmarksRepoInitialized,
    handleBookmarksRequestClone,
    openCloneDialogFromAction,
    coordinateInFlightCloneBeforeWindowClose,
    handleCloneDialogClose,
    handleCloneDialogCloned,
    handleWindowClosedLabel,
    handleRepoClosedId,
    handleRepoIdentitySaved,
  };
}
