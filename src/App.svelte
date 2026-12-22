<script lang="ts">
  // Turret 生产主应用壳：Tower 经典三栏布局、10E 全组件生产接线（Toolbar/Activity/Sidebar/StatusBanner/AiControls/Composer/FileList/DiffViewer/Settings）、双端动作路由与后端事件订阅
  import { onDestroy, onMount, untrack } from 'svelte';
  import type { FocusScope } from '$lib/actions';
  import {
    DEFAULT_MAIN_LAYOUT,
    IPC_COMMANDS,
    invokeCommand,
    listenIpcEvent,
    normalizeCommandError,
    type CommitRequest,
    type DiffBasis,
    type FileStatusEntry,
    type RepoSnapshot,
    type UnlistenFn,
  } from '$lib/ipc';
  import { PRODUCTION_DELIVERED_WAVES, actionsStore } from '$stores/actions.svelte';
  import {
    draftStore,
    evaluateAiConfigurationReadiness,
    invokeClearAiRuntimeConfig,
    invokeSyncAiRuntimeConfig,
    resolveDomFocusContext,
  } from '$stores/draft.svelte';
  import {
    createFocusStore,
    detectKeyboardPlatform,
    type KeyboardPlatform,
    type SidebarBranchInput,
    type SidebarSelectionItem,
  } from '$stores/focus.svelte';
  import { repoStore } from '$stores/repo.svelte';
  import {
    settingsStore,
    validateAiSettings,
    type AiSettingsState,
  } from '$stores/settings.svelte';
  import Sidebar from './components/sidebar/Sidebar.svelte';
  import Toolbar, {
    TOOLBAR_ACTION_IDS,
    invokeRefreshRepoSnapshot,
    type ToolbarActivitySummary,
  } from './components/toolbar/Toolbar.svelte';
  import Activity, {
    createActivityController,
    invokeCancelBackendOperation,
    type ActivityControllerState,
  } from './components/toolbar/Activity.svelte';
  import StatusBanner from './components/working-copy/StatusBanner.svelte';
  import AiControls from './components/working-copy/AiControls.svelte';
  import Composer from './components/working-copy/Composer.svelte';
  import FileList, {
    getStageablePaths,
    getUnstageablePaths,
    isStagedStatus,
    isUnstagedStatus,
  } from './components/working-copy/FileList.svelte';
  import DiffViewer, {
    type DiffSelectionTarget,
  } from './components/diff-viewer/DiffViewer.svelte';
  import AiSettings from './components/settings/AiSettings.svelte';
  import GeneralSettings from './components/settings/GeneralSettings.svelte';

  type ThemeMode = 'auto' | 'light' | 'dark';

  /** Tower 侧边栏严格五分区标识常量 */
  const TOWER_SIDEBAR_SECTIONS = [
    'WORKSPACE',
    'BRANCHES',
    'REMOTES',
    'TAGS',
    'SUBMODULES',
  ] as const;

  /** 后端仓库快照版本广播事件名（与 Rust REPO_SNAPSHOT_UPDATED_EVENT 对齐） */
  const REPO_SNAPSHOT_UPDATED_EVENT = 'turret:repo-snapshot-updated';

  /** 10E 原生菜单需要绑定的已交付动作全集 */
  const PRODUCTION_NATIVE_MENU_ACTION_IDS: readonly string[] = [
    TOOLBAR_ACTION_IDS.OPEN_REPO,
    TOOLBAR_ACTION_IDS.REFRESH,
    'view.working_copy',
    'view.diff_unified',
    'view.ignore_whitespace',
    'composer.ai_generate',
    'repo.commit',
    'working_copy.stage_all',
    'working_copy.unstage_all',
    'working_copy.toggle_stage_selected',
    'repo.operation_continue',
    'repo.operation_skip',
    'repo.operation_abort',
    'app.settings',
    'app.about',
    'help.documentation',
  ] as const;

  const VALID_FOCUS_SCOPES: ReadonlySet<FocusScope> = new Set<FocusScope>([
    'global',
    'bookmarks',
    'sidebar',
    'working_copy',
    'file_list',
    'composer',
    'commit_list',
    'stash_list',
    'diff_viewer',
    'text_input',
  ]);

  const appFocusStore = createFocusStore({
    actions: actionsStore,
    deliveredWaves: PRODUCTION_DELIVERED_WAVES,
  });

  const activityController = createActivityController();

  let themeMode = $state<ThemeMode>('auto');
  let systemPrefersDark = $state<boolean>(false);
  let activeView = $state<'working_copy'>('working_copy');
  let activeShellNotice = $state<string | null>(null);
  let activityOpen = $state<boolean>(false);
  let settingsOpen = $state<boolean>(false);
  let settingsTab = $state<'ai' | 'general'>('ai');
  let selectedFilePath = $state<string | null>(null);
  let diffBasis = $state<DiffBasis>('Unstaged');
  let ignoreWhitespace = $state<boolean>(false);
  let activityStateTick = $state<number>(0);
  let writeOperationSeq = 0;

  // 记录经 Toolbar 手动刷新签发的一次性 reloadToken，用于同版本刷新安全落库
  let pendingManualRefresh: {
    repoId: string;
    generation: number;
    reloadToken: string;
  } | null = null;

  // 追踪当前活跃 AI 生成对应的 Activity 任务 ID，用于按真实终态收口
  let activeAiActivityTaskId: string | null = null;
  let activeAiRequestId: string | null = null;

  const keyboardPlatform = $derived<KeyboardPlatform>(detectKeyboardPlatform());

  const activeLayout = $derived(
    repoStore.bootstrap?.defaultLayout ?? DEFAULT_MAIN_LAYOUT,
  );

  const shellLayoutStyle = $derived(
    `--sidebar-ratio: ${activeLayout.sidebarRatio ?? 0.1875}; --middle-ratio: ${activeLayout.middleRatio ?? 0.4375}; --right-ratio: ${activeLayout.rightRatio ?? 0.375}; --sidebar-width: ${activeLayout.sidebarWidth}px; --right-panel-width: ${activeLayout.rightPanelWidth}px; --working-copy-composer-ratio: ${activeLayout.workingCopyComposerRatio};`,
  );

  const resolvedDiffTheme = $derived<'light' | 'dark'>(
    themeMode === 'dark' || (themeMode === 'auto' && systemPrefersDark)
      ? 'dark'
      : 'light',
  );

  const activityState = $derived.by<ActivityControllerState>(() => {
    void activityStateTick;
    return activityController.getState();
  });

  const toolbarActivitySummary = $derived<ToolbarActivitySummary>({
    runningCount: activityState.summary.runningCount,
    failedCount: activityState.summary.failedCount,
    completedCount: activityState.summary.completedCount,
    cancelledCount: activityState.summary.cancelledCount,
    totalCount: activityState.summary.totalCount,
    activeTitle: activityState.summary.activeTitle,
    hasRunning: activityState.summary.hasRunning,
    hasFailure: activityState.summary.hasFailure,
  });

  const sidebarBranches = $derived.by<SidebarBranchInput[]>(() => {
    const snap = repoStore.snapshot;
    if (!snap || !snap.headBranch) {
      return [];
    }
    return [{ name: snap.headBranch, isHead: true }];
  });

  const selectedFileEntry = $derived.by<FileStatusEntry | null>(() => {
    const snap = repoStore.snapshot;
    if (!snap || selectedFilePath === null) {
      return null;
    }
    return snap.files.find((entry) => entry.repoPath === selectedFilePath) ?? null;
  });

  const diffTarget = $derived.by<DiffSelectionTarget | null>(() => {
    const snap = repoStore.snapshot;
    const entry = selectedFileEntry;
    if (!snap || !entry) {
      return null;
    }
    return {
      repoId: snap.repoId,
      repoPath: entry.repoPath,
      displayPath: entry.displayPath,
      stateVersion: snap.stateVersion,
      indexVersion: snap.indexVersion,
    };
  });

  /** 计算 AI 生产配置就绪态：复用 draft.svelte.ts 权威判定，未配置或凭据未就绪时严格禁用生成 */
  const aiReadiness = $derived(
    evaluateAiConfigurationReadiness(settingsStore.ai, {
      apiKeyUnavailable: settingsStore.apiKeyUnavailable,
      apiKeyError: settingsStore.apiKeyError,
    }),
  );

  const bootstrapHealthText = $derived.by(() => {
    if (repoStore.lastError) {
      return `IPC Error (${repoStore.lastError.code}): ${repoStore.lastError.message}`;
    }
    if (repoStore.bootstrap) {
      return `IPC Ready · ${repoStore.bootstrap.platform}/${repoStore.bootstrap.arch}`;
    }
    if (repoStore.isNonTauriFallback) {
      return 'Browser Preview Mode (Non-Tauri Fallback)';
    }
    return 'Initializing IPC...';
  });

  function nextOperationId(prefix: string): string {
    writeOperationSeq += 1;
    return `op-${prefix}-${Date.now()}-${writeOperationSeq}`;
  }

  function isTextInputElement(element: Element | null): boolean {
    if (!element) {
      return false;
    }
    if (element instanceof HTMLInputElement || element instanceof HTMLTextAreaElement) {
      return !element.readOnly && !element.disabled;
    }
    if (element instanceof HTMLElement && element.isContentEditable) {
      return true;
    }
    return false;
  }

  function resolveFocusScopeFromElement(element: Element | null): FocusScope {
    const scopeHost = element?.closest('[data-focus-scope]');
    const rawScope = scopeHost?.getAttribute('data-focus-scope') ?? null;
    if (rawScope && VALID_FOCUS_SCOPES.has(rawScope as FocusScope)) {
      return rawScope as FocusScope;
    }
    return 'working_copy';
  }

  function syncFocusFromDom(): { scope: FocusScope; isTextInput: boolean } {
    const active = typeof document !== 'undefined' ? document.activeElement : null;
    const domCtx = resolveDomFocusContext(active, 'working_copy');
    const isTextInput = domCtx.isTextInputFocused || isTextInputElement(active);
    const scope = VALID_FOCUS_SCOPES.has(domCtx.focusScope)
      ? domCtx.focusScope
      : resolveFocusScopeFromElement(active);
    actionsStore.setFocusState(scope, isTextInput);
    appFocusStore.setScope(scope, { isTextInputFocused: isTextInput });
    return { scope, isTextInput };
  }

  function buildActionContext(scope: FocusScope, isTextInput: boolean) {
    const snap = repoStore.snapshot;
    return {
      focusScope: scope,
      isTextInputFocused: isTextInput,
      hasRepo: repoStore.hasRepo,
      hasSelection: selectedFileEntry !== null,
      hasStagedChanges: repoStore.hasStagedChanges,
      hasUnstagedChanges: snap !== null && snap.allowedActions.canStage,
      hasActiveOperation: repoStore.hasActiveOperation,
      hasUpstream: false,
      isBusy: repoStore.isBusy,
    };
  }

  function handleGlobalKeyDown(event: KeyboardEvent): void {
    if (event.defaultPrevented) {
      return;
    }
    const { scope, isTextInput } = syncFocusFromDom();
    void actionsStore.handleKeyDown(event, buildActionContext(scope, isTextInput));
  }

  function setThemeMode(mode: ThemeMode): void {
    themeMode = mode;
    if (typeof document === 'undefined') {
      return;
    }
    if (mode === 'auto') {
      delete document.documentElement.dataset.theme;
    } else {
      document.documentElement.dataset.theme = mode;
    }
  }

  /** 将最新仓库快照统一同步至 repoStore、focusStore、draftStore 与选中文件状态 */
  function syncStoresAfterSnapshotApplied(nextSnap: RepoSnapshot, switchedRepo: boolean): void {
    appFocusStore.syncFromRepoSnapshot(nextSnap, { isBusy: repoStore.isBusy });
    if (switchedRepo) {
      selectedFilePath = nextSnap.files[0]?.repoPath ?? null;
      draftStore.resetForRepoSwitch(nextSnap.repoId, nextSnap.indexVersion);
      return;
    }
    if (
      selectedFilePath !== null &&
      !nextSnap.files.some((entry) => entry.repoPath === selectedFilePath)
    ) {
      selectedFilePath = nextSnap.files[0]?.repoPath ?? null;
    }
  }

  /** 应用经 Toolbar 或外部刷新返回的仓库快照（跨仓切换自动递增代数，同仓刷新安全使用 reloadToken） */
  function handleIncomingSnapshot(nextSnap: RepoSnapshot): void {
    const currentRepoId = repoStore.activeRepoId;
    if (currentRepoId !== nextSnap.repoId) {
      pendingManualRefresh = null;
      const gen = repoStore.selectRepo(nextSnap.repoId);
      if (repoStore.applySnapshot(nextSnap, { generation: gen })) {
        syncStoresAfterSnapshotApplied(nextSnap, true);
      }
      return;
    }

    const gen = repoStore.selectionGeneration;
    let reloadToken: string | undefined = undefined;
    if (
      pendingManualRefresh !== null &&
      pendingManualRefresh.repoId === nextSnap.repoId &&
      pendingManualRefresh.generation === gen
    ) {
      reloadToken = pendingManualRefresh.reloadToken;
      pendingManualRefresh = null;
    }
    if (repoStore.applySnapshot(nextSnap, { generation: gen, reloadToken })) {
      syncStoresAfterSnapshotApplied(nextSnap, false);
    }
  }

  /** 手动刷新当前仓库快照（经 Activity 记录任务、通过 reloadToken 保护并交由 Toolbar 复核归属） */
  async function handleRefreshRepo(repoId: string): Promise<RepoSnapshot | undefined> {
    const gen = repoStore.selectionGeneration;
    const reloadToken = repoStore.issueReloadToken(repoId);
    pendingManualRefresh = { repoId, generation: gen, reloadToken };

    const opId = nextOperationId('refresh');
    const task = activityController.startTask({
      operationId: opId,
      repoId,
      title: `Refresh ${repoStore.snapshot?.worktreePath ?? repoId}`,
      operationType: 'refresh',
      cancellable: false,
      select: false,
    });

    try {
      const refreshed = await invokeRefreshRepoSnapshot(repoId);
      activityController.completeTask(task.taskId, {
        message: `刷新完成 (state v${refreshed.stateVersion})`,
      });
      return refreshed;
    } catch (err) {
      if (
        pendingManualRefresh?.repoId === repoId &&
        pendingManualRefresh.reloadToken === reloadToken
      ) {
        pendingManualRefresh = null;
      }
      const normalized = normalizeCommandError(err);
      activityController.failTask(task.taskId, normalized);
      throw normalized;
    }
  }

  /** 为 Composer 与取消后重扫提供带跨仓代数保护的最新快照拉取 */
  async function rescanRepoSnapshot(repoId: string): Promise<RepoSnapshot> {
    const capturedGen = repoStore.selectionGeneration;
    const reloadToken = repoStore.issueReloadToken(repoId);
    const refreshed = await invokeRefreshRepoSnapshot(repoId);
    if (
      repoStore.activeRepoId === repoId &&
      repoStore.selectionGeneration === capturedGen
    ) {
      if (
        repoStore.applySnapshot(refreshed, {
          generation: capturedGen,
          reloadToken,
        })
      ) {
        syncStoresAfterSnapshotApplied(refreshed, false);
      }
    }
    return refreshed;
  }

  /** 执行暂存或取消暂存操作：按 operationId 接入 Activity 真实后端取消闭环，取消或失败后完成仓库重扫再落定终态 */
  async function runStageOrUnstagePaths(
    kind: 'stage' | 'unstage',
    paths: string[],
  ): Promise<void> {
    const snap = repoStore.snapshot;
    if (!snap || paths.length === 0) {
      return;
    }
    const targetRepoId = snap.repoId;
    const capturedGen = repoStore.selectionGeneration;
    const operationId = nextOperationId(kind);
    const task = activityController.startTask({
      operationId,
      repoId: targetRepoId,
      title: `${kind === 'stage' ? 'Stage' : 'Unstage'} (${paths.length} file${paths.length > 1 ? 's' : ''})`,
      operationType: kind,
      cancellable: true,
      backendCancellable: true,
      onCancel: () => invokeCancelBackendOperation(operationId, targetRepoId),
      select: false,
    });

    repoStore.setBusy(true);
    try {
      const command =
        kind === 'stage'
          ? IPC_COMMANDS.REPO_STAGE_PATHS
          : IPC_COMMANDS.REPO_UNSTAGE_PATHS;
      const nextSnap = await invokeCommand(command, {
        request: {
          repoId: targetRepoId,
          paths,
          operationId,
          expectedStateVersion: snap.stateVersion,
          expectedIndexVersion: snap.indexVersion,
        },
      });
      if (
        repoStore.activeRepoId === targetRepoId &&
        repoStore.selectionGeneration === capturedGen &&
        repoStore.applySnapshot(nextSnap, { generation: capturedGen })
      ) {
        syncStoresAfterSnapshotApplied(nextSnap, false);
      }
      activityController.completeTask(task.taskId, {
        message: `${kind === 'stage' ? '暂存' : '取消暂存'}完成 (state v${nextSnap.stateVersion})`,
      });
    } catch (err) {
      const normalized = normalizeCommandError(err);
      if (normalized.code === 'Cancelled') {
        let rescannedVersion: number | null = normalized.latestStateVersion ?? null;
        try {
          const rescanned = await rescanRepoSnapshot(targetRepoId);
          rescannedVersion = rescanned.stateVersion;
        } catch {
          // 重扫失败不阻断已取消终态收口，保留后端回报版本号
        }
        activityController.markCancelled(task.taskId, {
          stateVersion: rescannedVersion,
        });
      } else {
        activityController.failTask(task.taskId, normalized);
      }
      throw normalized;
    } finally {
      repoStore.setBusy(false);
    }
  }

  /** 执行生产提交流程：将 repo_commit 的 operationId 绑定至 Activity 真实取消路径，取消时待底层终态并完成重扫后再收口 */
  async function executeRepoCommit(request: CommitRequest): Promise<RepoSnapshot> {
    const task = activityController.startTask({
      operationId: request.operationId,
      repoId: request.repoId,
      title: request.amend ? 'Git Commit (Amend)' : 'Git Commit',
      operationType: 'commit',
      cancellable: true,
      backendCancellable: true,
      phase: 'running hooks & commit',
      onCancel: () => invokeCancelBackendOperation(request.operationId, request.repoId),
      select: true,
    });

    repoStore.setBusy(true);
    try {
      const committedSnap = await invokeCommand(IPC_COMMANDS.REPO_COMMIT, { request });
      activityController.completeTask(task.taskId, {
        message: `提交成功 (state v${committedSnap.stateVersion})`,
      });
      return committedSnap;
    } catch (err) {
      const normalized = normalizeCommandError(err);
      if (normalized.code === 'Cancelled') {
        let rescannedVersion: number | null = normalized.latestStateVersion ?? null;
        try {
          const rescanned = await rescanRepoSnapshot(request.repoId);
          rescannedVersion = rescanned.stateVersion;
        } catch {
          // 重扫异常时沿用后端回传的最新状态版本
        }
        activityController.markCancelled(task.taskId, {
          stateVersion: rescannedVersion,
        });
      } else {
        activityController.failTask(task.taskId, normalized);
      }
      throw normalized;
    } finally {
      repoStore.setBusy(false);
    }
  }

  /** 将已校验的 AI 非敏感设置经 action_dispatch 同步到 Rust 运行时配置（P0-04） */
  async function syncAiRuntimeConfigToBackend(aiState: AiSettingsState): Promise<void> {
    const validation = validateAiSettings(aiState);
    if (!validation.valid) {
      try {
        await invokeClearAiRuntimeConfig();
      } catch {
        // 非 Tauri 预览环境忽略清理异常
      }
      return;
    }
    try {
      await invokeSyncAiRuntimeConfig({
        baseUrl: aiState.baseUrl,
        model: aiState.model,
        systemPrompt: aiState.systemPrompt,
        charBudget: aiState.charBudget,
        includeRecentTitles: aiState.includeRecentTitles,
        recentTitleLimit: aiState.recentTitleLimit,
        apiKeyConfigured: aiState.apiKeyConfigured,
      });
    } catch {
      // 非 Tauri 预览环境或后端拒绝时保持前端安全未配置门控，不阻塞界面渲染
    }
  }

  function handleSelectFile(entry: FileStatusEntry | null): void {
    selectedFilePath = entry?.repoPath ?? null;
    if (!entry) {
      return;
    }
    const hasStaged = isStagedStatus(entry.indexStatus);
    const hasUnstaged = isUnstagedStatus(entry.worktreeStatus);
    if (hasStaged && !hasUnstaged) {
      diffBasis = 'Staged';
    } else if (hasUnstaged && !hasStaged) {
      diffBasis = 'Unstaged';
    }
  }

  function handleSidebarSelect(item: SidebarSelectionItem): void {
    if (item.id === 'workspace:working_copy') {
      activeView = 'working_copy';
      activeShellNotice = null;
    }
  }

  function handleAiGenerateStart(request: {
    repoId: string;
    requestId: string;
    operationId: string;
  }): void {
    const task = activityController.startTask({
      operationId: request.operationId,
      requestId: request.requestId,
      repoId: request.repoId,
      title: 'AI Commit Message Generation',
      operationType: 'ai_generate',
      cancellable: true,
      phase: 'streaming',
      onCancel: async () => {
        await draftStore.stopAiGeneration('user_cancel');
      },
      select: false,
    });
    activeAiActivityTaskId = task.taskId;
    activeAiRequestId = request.requestId;
  }

  function handleAiGenerateCancel(): void {
    if (activeAiActivityTaskId !== null) {
      activityController.markCancelled(activeAiActivityTaskId, {
        message: 'AI 提交信息生成已取消',
      });
      activeAiActivityTaskId = null;
      activeAiRequestId = null;
    }
  }

  /** 解析后端仓库快照广播事件载荷（同时兼容直接推送与 IpcEventEnvelope 封装） */
  function extractBroadcastSnapshot(raw: unknown): RepoSnapshot | null {
    if (raw === null || typeof raw !== 'object') {
      return null;
    }
    const directSnapshot = Reflect.get(raw, 'snapshot');
    if (
      directSnapshot !== null &&
      typeof directSnapshot === 'object' &&
      typeof Reflect.get(directSnapshot, 'repoId') === 'string'
    ) {
      return directSnapshot as RepoSnapshot;
    }
    const nestedPayload = Reflect.get(raw, 'payload');
    if (nestedPayload !== null && typeof nestedPayload === 'object') {
      const innerSnapshot = Reflect.get(nestedPayload, 'snapshot');
      if (
        innerSnapshot !== null &&
        typeof innerSnapshot === 'object' &&
        typeof Reflect.get(innerSnapshot, 'repoId') === 'string'
      ) {
        return innerSnapshot as RepoSnapshot;
      }
    }
    return null;
  }

  // 订阅 ActivityController 状态变更以驱动工具栏活动徽章与抽屉同步
  $effect(() => {
    const unsubscribe = activityController.subscribe(() => {
      untrack(() => {
        activityStateTick += 1;
      });
    });
    return () => {
      unsubscribe();
    };
  });

  // 同步 AI 生成终态到对应 Activity 任务，确保终态自动解绑监听
  $effect(() => {
    const phase = draftStore.streamPhase;
    const streamError = draftStore.streamError;
    const currentTaskId = activeAiActivityTaskId;
    const currentReqId = activeAiRequestId;
    if (currentTaskId === null || currentReqId === null) {
      return;
    }
    if (phase === 'completed') {
      untrack(() => {
        activityController.completeTask(currentTaskId, {
          message: 'AI 提交信息生成完成',
        });
        activeAiActivityTaskId = null;
        activeAiRequestId = null;
      });
    } else if (phase === 'failed') {
      untrack(() => {
        activityController.failTask(
          currentTaskId,
          streamError ?? 'AI 提交信息生成失败',
        );
        activeAiActivityTaskId = null;
        activeAiRequestId = null;
      });
    } else if (phase === 'cancelled') {
      untrack(() => {
        activityController.markCancelled(currentTaskId, {
          message: 'AI 提交信息生成已取消',
        });
        activeAiActivityTaskId = null;
        activeAiRequestId = null;
      });
    }
  });

  onDestroy(() => {
    activityController.dispose();
  });

  onMount(() => {
    syncFocusFromDom();

    let mediaQuery: MediaQueryList | null = null;
    const handleColorSchemeChange = (event: MediaQueryListEvent): void => {
      systemPrefersDark = event.matches;
    };
    if (typeof window !== 'undefined' && typeof window.matchMedia === 'function') {
      mediaQuery = window.matchMedia('(prefers-color-scheme: dark)');
      systemPrefersDark = mediaQuery.matches;
      mediaQuery.addEventListener?.('change', handleColorSchemeChange);
    }

    const unregisters = [
      actionsStore.registerHandler('view.working_copy', () => {
        activeView = 'working_copy';
        activeShellNotice = null;
      }),
      actionsStore.registerHandler('app.about', () => {
        activeShellNotice = 'Turret v0.1.0 — Cross-platform Git Client (10E Production Shell)';
      }),
      actionsStore.registerHandler('help.documentation', () => {
        activeShellNotice = 'Turret Documentation: Refer to docs/PROJECT_SPEC.md';
      }),
      actionsStore.registerHandler('app.settings', () => {
        settingsOpen = !settingsOpen;
      }),
      actionsStore.registerHandler('view.diff_unified', () => {
        // 10E 交付 Unified Diff 模式，触发动作保证选中态与视图同步
      }),
      actionsStore.registerHandler('view.ignore_whitespace', () => {
        ignoreWhitespace = !ignoreWhitespace;
      }),
      actionsStore.registerHandler('working_copy.stage_all', async () => {
        const snap = repoStore.snapshot;
        if (!snap) {
          return;
        }
        const paths = getStageablePaths(snap.files);
        if (paths.length > 0) {
          await runStageOrUnstagePaths('stage', paths);
        }
      }),
      actionsStore.registerHandler('working_copy.unstage_all', async () => {
        const snap = repoStore.snapshot;
        if (!snap) {
          return;
        }
        const paths = getUnstageablePaths(snap.files);
        if (paths.length > 0) {
          await runStageOrUnstagePaths('unstage', paths);
        }
      }),
      actionsStore.registerHandler('working_copy.toggle_stage_selected', async () => {
        const entry = selectedFileEntry;
        if (!entry) {
          return;
        }
        const hasStaged = isStagedStatus(entry.indexStatus);
        const hasUnstaged = isUnstagedStatus(entry.worktreeStatus);
        if (hasStaged && !hasUnstaged) {
          await runStageOrUnstagePaths('unstage', [entry.repoPath]);
        } else {
          await runStageOrUnstagePaths('stage', [entry.repoPath]);
        }
      }),
      actionsStore.registerHandler('repo.commit', async () => {
        const snap = repoStore.snapshot;
        if (
          !snap ||
          repoStore.isBusy ||
          draftStore.submitting ||
          draftStore.repoId !== snap.repoId ||
          draftStore.subject.trim().length === 0
        ) {
          return;
        }
        if (!draftStore.amend && !snap.allowedActions.canCommit) {
          return;
        }
        const res = await draftStore.commit(
          {
            repoId: snap.repoId,
            stateVersion: snap.stateVersion,
            indexVersion: snap.indexVersion,
          },
          executeRepoCommit,
          {
            refreshSnapshot: rescanRepoSnapshot,
            onSnapshotRefreshed: handleIncomingSnapshot,
          },
        );
        if (res.ok && res.snapshot !== null) {
          handleIncomingSnapshot(res.snapshot);
        }
      }),
    ];

    let mounted = true;
    let unlistenSnapshotBroadcast: UnlistenFn | null = null;
    void listenIpcEvent<unknown>(REPO_SNAPSHOT_UPDATED_EVENT, (envelope) => {
      if (!mounted) {
        return;
      }
      const nextSnap = extractBroadcastSnapshot(envelope);
      if (!nextSnap) {
        return;
      }
      if (repoStore.activeRepoId !== nextSnap.repoId) {
        return;
      }
      const currentGen = repoStore.selectionGeneration;
      if (repoStore.applySnapshot(nextSnap, { generation: currentGen })) {
        syncStoresAfterSnapshotApplied(nextSnap, false);
      }
    })
      .then((unlisten) => {
        if (!mounted) {
          unlisten();
          return;
        }
        unlistenSnapshotBroadcast = unlisten;
      })
      .catch(() => {
        // 非 Tauri 预览或监听异常时安全兜底
      });

    void repoStore.bootstrapApp();
    void settingsStore.load().then(() => {
      if (mounted) {
        void syncAiRuntimeConfigToBackend(settingsStore.ai);
      }
    });

    return () => {
      mounted = false;
      mediaQuery?.removeEventListener?.('change', handleColorSchemeChange);
      unlistenSnapshotBroadcast?.();
      unlistenSnapshotBroadcast = null;
      for (const unregister of unregisters) {
        unregister();
      }
    };
  });
</script>

<svelte:window
  onkeydown={handleGlobalKeyDown}
  onfocusin={syncFocusFromDom}
  onfocusout={syncFocusFromDom}
/>

<div class="turret-shell" style={shellLayoutStyle}>
  <!-- 顶部工具栏：正式接入 Toolbar.svelte（本地打开仓库、手动刷新、同源菜单/快捷键防重与活动切换） -->
  <div class="turret-toolbar-slot" data-testid="toolbar-slot">
    <Toolbar
      snapshot={repoStore.snapshot}
      repoGeneration={repoStore.selectionGeneration}
      actions={actionsStore}
      focusScope={actionsStore.activeFocusScope}
      isTextInputFocused={actionsStore.isTextInputFocused}
      hasSelection={selectedFileEntry !== null}
      isBusy={repoStore.isBusy}
      platform={keyboardPlatform}
      deliveredWaves={PRODUCTION_DELIVERED_WAVES}
      {activityOpen}
      activitySummary={toolbarActivitySummary}
      nativeMenuActionIds={PRODUCTION_NATIVE_MENU_ACTION_IDS}
      onRefreshRepo={handleRefreshRepo}
      onSnapshotUpdated={handleIncomingSnapshot}
      onToggleActivity={(nextOpen) => {
        activityOpen = nextOpen;
      }}
    />
  </div>

  {#if activeShellNotice}
    <div class="shell-notice-bar" role="status">
      <span>{activeShellNotice}</span>
      <button
        type="button"
        class="notice-close-btn"
        onclick={() => {
          activeShellNotice = null;
        }}
      >
        Dismiss
      </button>
    </div>
  {/if}

  {#if settingsOpen}
    <section
      class="settings-drawer"
      data-testid="settings-drawer"
      aria-label="应用与 AI 设置面板"
    >
      <div class="settings-drawer-header">
        <div class="settings-tabs" role="tablist" aria-label="设置分类">
          <button
            type="button"
            role="tab"
            class={['settings-tab-btn', settingsTab === 'ai' && 'settings-tab-btn-active']}
            aria-selected={settingsTab === 'ai'}
            onclick={() => {
              settingsTab = 'ai';
            }}
          >
            AI Settings
          </button>
          <button
            type="button"
            role="tab"
            class={[
              'settings-tab-btn',
              settingsTab === 'general' && 'settings-tab-btn-active',
            ]}
            aria-selected={settingsTab === 'general'}
            onclick={() => {
              settingsTab = 'general';
            }}
          >
            General Settings
          </button>
        </div>
        <button
          type="button"
          class="notice-close-btn"
          onclick={() => {
            settingsOpen = false;
          }}
        >
          关闭设置
        </button>
      </div>
      <div class="settings-drawer-body">
        {#if settingsTab === 'ai'}
          <AiSettings
            store={settingsStore}
            autoLoad={false}
            onSaved={(savedAi) => {
              void syncAiRuntimeConfigToBackend(savedAi);
            }}
            onReset={(resetAi) => {
              void syncAiRuntimeConfigToBackend(resetAi);
            }}
            onApiKeyChange={() => {
              void syncAiRuntimeConfigToBackend(settingsStore.ai);
            }}
          />
        {:else}
          <GeneralSettings store={settingsStore} autoLoad={false} />
        {/if}
      </div>
    </section>
  {/if}

  <!-- Tower 经典三栏主体区 -->
  <div class="workspace-columns" data-testid="workspace-columns">
    <!-- 左栏：严格按 Tower 五分区顺序组织（WORKSPACE / BRANCHES / REMOTES / TAGS / SUBMODULES） -->
    <div
      class="sidebar-column"
      data-testid="sidebar-slot"
      data-focus-scope="sidebar"
      data-sidebar-sections={TOWER_SIDEBAR_SECTIONS.join(',')}
    >
      <Sidebar
        workingCopyChangeCount={repoStore.snapshot?.files.length ?? 0}
        branches={sidebarBranches}
        selectedId={activeView === 'working_copy' ? 'workspace:working_copy' : null}
        deliveredWaves={PRODUCTION_DELIVERED_WAVES}
        focus={appFocusStore}
        platform={keyboardPlatform}
        onSelect={handleSidebarSelect}
      />
    </div>

    <!-- 左-中栏分隔线 -->
    <div
      class="splitter-vertical"
      data-testid="splitter-left-center"
      role="separator"
      aria-orientation="vertical"
      aria-label="左侧栏与中栏分隔线"
    ></div>

    <!-- 中栏：Working Copy 垂直分栏（状态横幅 + AI/提交面板 + 变更文件列表） -->
    <main
      class="center-column"
      data-testid="center-slot"
      data-focus-scope="working_copy"
    >
      <div class="working-copy-split" data-testid="working-copy-split">
        <section
          class="status-banner-slot"
          data-testid="status-banner-slot"
          aria-label="仓库状态横幅"
        >
          {#if repoStore.snapshot || repoStore.lastError}
            <StatusBanner
              snapshot={repoStore.snapshot}
              lastError={repoStore.lastError}
              isBusy={repoStore.isBusy}
              onDismissError={() => repoStore.setError(null)}
            />
          {:else}
            <span class="muted-text">
              Working Copy — Open a local repository to inspect status.
            </span>
          {/if}
        </section>

        <section
          class="composer-slot"
          data-testid="composer-slot"
          data-focus-scope="composer"
          aria-label="提交信息与 AI 生成面板"
        >
          <AiControls
            store={draftStore}
            actions={actionsStore}
            snapshot={repoStore.snapshot}
            aiConfigured={aiReadiness.configured}
            aiUnconfiguredReason={aiReadiness.reason ?? undefined}
            isBusy={repoStore.isBusy}
            platform={keyboardPlatform}
            listenGlobalShortcut={false}
            disableLocalShortcutListener={true}
            onGenerateStart={handleAiGenerateStart}
            onGenerateCancel={handleAiGenerateCancel}
            onOpenAiSettings={() => {
              settingsTab = 'ai';
              settingsOpen = true;
            }}
          />
          <Composer
            store={draftStore}
            snapshot={repoStore.snapshot}
            isBusy={repoStore.isBusy}
            commitExecutor={executeRepoCommit}
            refreshSnapshot={rescanRepoSnapshot}
            onCommitSuccess={handleIncomingSnapshot}
            onSnapshotRefreshed={handleIncomingSnapshot}
          />
        </section>

        <!-- Working Copy 上下分隔线 -->
        <div
          class="splitter-horizontal"
          data-testid="splitter-working-copy"
          role="separator"
          aria-orientation="horizontal"
          aria-label="提交面板与变更文件列表分隔线"
        ></div>

        <section
          class="file-list-slot"
          data-testid="file-list-slot"
          data-focus-scope="file_list"
          aria-label="变更文件列表"
        >
          <FileList
            repoId={repoStore.activeRepoId}
            files={repoStore.snapshot?.files ?? []}
            allowedActions={repoStore.snapshot?.allowedActions}
            isBusy={repoStore.isBusy}
            selectedPath={selectedFilePath}
            focus={appFocusStore}
            onSelectFile={handleSelectFile}
            onStagePaths={(paths) => runStageOrUnstagePaths('stage', paths)}
            onUnstagePaths={(paths) => runStageOrUnstagePaths('unstage', paths)}
            onStageAll={(paths) => runStageOrUnstagePaths('stage', paths)}
            onUnstageAll={(paths) => runStageOrUnstagePaths('unstage', paths)}
          />
        </section>
      </div>
    </main>

    <!-- 中-右栏分隔线 -->
    <div
      class="splitter-vertical"
      data-testid="splitter-center-right"
      role="separator"
      aria-orientation="vertical"
      aria-label="中栏与右栏分隔线"
    ></div>

    <!-- 右栏：正式接入 DiffViewer.svelte（覆盖 Shiki ES Worker 生产构建）与 Bootstrap 状态概览 -->
    <section
      class="right-column"
      data-testid="right-slot"
      data-focus-scope="diff_viewer"
      aria-label="Diff 与详情检视区"
    >
      <div class="diff-viewer-slot" data-testid="diff-viewer-slot">
        <div class="diff-viewer-surface">
          <DiffViewer
            target={diffTarget}
            basis={diffBasis}
            ignoreWhitespace={ignoreWhitespace}
            theme={resolvedDiffTheme}
            onBasisChange={(nextBasis) => {
              diffBasis = nextBasis;
            }}
            onIgnoreWhitespaceChange={(nextIgnore) => {
              ignoreWhitespace = nextIgnore;
            }}
          />
        </div>

        {#if !repoStore.hasRepo}
          <div class="bootstrap-card">
            <h2 class="panel-heading">Bootstrap &amp; Diff Inspector</h2>
            {#if repoStore.bootstrap}
              <dl class="meta-grid">
                <dt>App</dt>
                <dd>
                  {repoStore.bootstrap.appName} v{repoStore.bootstrap.appVersion}
                </dd>
                <dt>Platform</dt>
                <dd>
                  {repoStore.bootstrap.platform} ({repoStore.bootstrap.arch})
                </dd>
                <dt>Git</dt>
                <dd>
                  {repoStore.bootstrap.gitAvailable
                    ? repoStore.bootstrap.gitVersion ?? 'Available'
                    : 'Unavailable'}
                </dd>
                <dt>Diff Limits</dt>
                <dd>
                  {repoStore.bootstrap.diffThresholds.maxDiffLines} lines /
                  {repoStore.bootstrap.diffThresholds.maxDiffBytes} bytes /
                  {repoStore.bootstrap.diffThresholds.maxDiffLineChars} chars
                </dd>
              </dl>
            {:else if repoStore.lastError}
              <p class="error-banner">
                [{repoStore.lastError.code}] {repoStore.lastError.message}
              </p>
            {:else}
              <p class="muted-text">
                {repoStore.isNonTauriFallback
                  ? 'Running outside Tauri desktop shell. IPC runtime checks are in preview mode.'
                  : 'Waiting for Tauri app_bootstrap response...'}
              </p>
            {/if}
          </div>
        {/if}
      </div>
    </section>
  </div>

  <!-- 非模态活动输出与取消抽屉（操作期间不锁死工作区文件列表与 Diff 浏览） -->
  <section class="activity-slot" data-testid="activity-slot" aria-live="polite">
    <Activity
      controller={activityController}
      open={activityOpen}
      listenCommitHookEvents={true}
      disposeOnUnmount={false}
      onClose={() => {
        activityOpen = false;
      }}
    />
  </section>

  <!-- 底部状态栏与明暗主题切换器 -->
  <footer class="turret-statusbar" data-testid="statusbar-slot">
    <div class="statusbar-left">
      <span>{bootstrapHealthText}</span>
      <span class="statusbar-divider">|</span>
      <span>focusScope: {actionsStore.activeFocusScope}</span>
      <span class="statusbar-divider">|</span>
      <span>textInput: {actionsStore.isTextInputFocused ? 'true' : 'false'}</span>
      <span class="statusbar-divider">|</span>
      <span>stateVersion: {repoStore.stateVersion}</span>
    </div>

    <div class="theme-switcher" role="group" aria-label="界面主题切换">
      {#each ['auto', 'light', 'dark'] as mode (mode)}
        <button
          type="button"
          class={['theme-btn', themeMode === mode && 'theme-btn-active']}
          aria-pressed={themeMode === mode}
          onclick={() => setThemeMode(mode as ThemeMode)}
        >
          {mode}
        </button>
      {/each}
    </div>
  </footer>
</div>

<style>
  .turret-shell {
    display: flex;
    flex-direction: column;
    height: 100%;
    width: 100%;
    background: var(--bg-app);
    color: var(--text-primary);
  }

  .turret-toolbar-slot {
    flex-shrink: 0;
  }

  .shell-notice-bar {
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding: var(--space-1) var(--space-3);
    background: var(--bg-selected);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
    font-size: var(--font-size-sm);
  }

  .notice-close-btn {
    padding: var(--space-half) var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    color: var(--text-primary);
    font-size: var(--font-size-xs);
    cursor: pointer;
  }

  .settings-drawer {
    display: flex;
    flex-direction: column;
    max-height: 45%;
    border-bottom: var(--space-hairline) solid var(--border-strong);
    background: var(--bg-panel);
    overflow: hidden;
    flex-shrink: 0;
  }

  .settings-drawer-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    padding: var(--space-1) var(--space-3);
    background: var(--bg-toolbar);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
  }

  .settings-tabs {
    display: flex;
    align-items: center;
    gap: var(--space-1);
  }

  .settings-tab-btn {
    padding: var(--space-half) var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    color: var(--text-secondary);
    font-size: var(--font-size-xs);
    cursor: pointer;
  }

  .settings-tab-btn-active {
    background: var(--bg-selected);
    border-color: var(--accent-primary);
    color: var(--text-primary);
    font-weight: 600;
  }

  .settings-drawer-body {
    overflow-y: auto;
    padding: var(--space-2) var(--space-3);
  }

  .workspace-columns {
    display: flex;
    flex: 1;
    min-width: 0;
    min-height: 0;
    overflow: hidden;
  }

  .sidebar-column {
    flex: var(--sidebar-ratio) 1 0%;
    min-width: var(--sidebar-min-width);
    background: var(--bg-sidebar);
    display: flex;
    flex-direction: column;
    overflow-y: auto;
  }

  .splitter-vertical {
    width: var(--splitter-size);
    background: var(--splitter-color);
    flex-shrink: 0;
  }

  .splitter-horizontal {
    height: var(--splitter-size);
    background: var(--splitter-color);
    flex-shrink: 0;
  }

  .center-column {
    flex: var(--middle-ratio) 1 0%;
    min-width: var(--center-min-width);
    display: flex;
    flex-direction: column;
    background: var(--bg-panel);
    overflow: hidden;
  }

  .working-copy-split {
    display: flex;
    flex-direction: column;
    height: 100%;
    min-height: 0;
  }

  .status-banner-slot {
    padding: var(--space-1) var(--space-2);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
    background: var(--bg-surface);
    font-size: var(--font-size-sm);
    flex-shrink: 0;
  }

  .composer-slot {
    flex: 0 0 calc(var(--working-copy-composer-ratio) * 100%);
    min-height: var(--composer-min-height);
    padding: var(--space-2);
    display: flex;
    flex-direction: column;
    gap: var(--space-2);
    background: var(--bg-panel);
    overflow-y: auto;
  }

  .file-list-slot {
    flex: 1;
    min-height: 0;
    display: flex;
    flex-direction: column;
    overflow: hidden;
  }

  .right-column {
    flex: var(--right-ratio) 1 0%;
    min-width: var(--right-panel-min-width);
    background: var(--bg-panel);
    display: flex;
    flex-direction: column;
    overflow: hidden;
  }

  .diff-viewer-slot {
    display: flex;
    flex-direction: column;
    flex: 1;
    min-height: 0;
    gap: var(--space-2);
    padding: var(--space-2);
    overflow-y: auto;
  }

  .diff-viewer-surface {
    display: flex;
    flex-direction: column;
    flex: 1;
    min-height: 0;
  }

  .panel-heading {
    margin: 0 0 var(--space-2) 0;
    font-size: var(--font-size-sm);
    font-weight: 600;
    color: var(--text-secondary);
  }

  .bootstrap-card {
    padding: var(--space-3);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-md);
    background: var(--bg-surface);
    font-size: var(--font-size-sm);
    flex-shrink: 0;
  }

  .meta-grid {
    display: grid;
    grid-template-columns: var(--meta-label-width) 1fr;
    gap: var(--space-1) var(--space-3);
    margin: 0;
  }

  .meta-grid dt {
    color: var(--text-muted);
    font-weight: 500;
  }

  .meta-grid dd {
    margin: 0;
    font-family: var(--font-mono);
    word-break: break-word;
  }

  .error-banner {
    margin: 0;
    padding: var(--space-2);
    border-radius: var(--radius-sm);
    background: var(--status-error-bg);
    color: var(--status-error-text);
  }

  .muted-text {
    margin: 0;
    color: var(--text-muted);
    font-size: var(--font-size-sm);
  }

  .activity-slot {
    flex-shrink: 0;
  }

  .turret-statusbar {
    display: flex;
    align-items: center;
    justify-content: space-between;
    height: var(--statusbar-height);
    padding: 0 var(--space-3);
    background: var(--bg-toolbar);
    border-top: var(--space-hairline) solid var(--border-subtle);
    font-size: var(--font-size-xs);
    color: var(--text-secondary);
    flex-shrink: 0;
  }

  .statusbar-left {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    overflow: hidden;
    white-space: nowrap;
  }

  .statusbar-divider {
    color: var(--border-strong);
  }

  .theme-switcher {
    display: flex;
    align-items: center;
    gap: var(--space-1);
  }

  .theme-btn {
    padding: var(--space-hairline) var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    color: var(--text-secondary);
    font-size: var(--font-size-xs);
    cursor: pointer;
    text-transform: capitalize;
  }

  .theme-btn-active {
    background: var(--accent-primary);
    color: var(--accent-contrast);
    border-color: var(--accent-primary);
  }
</style>
