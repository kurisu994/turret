<script module lang="ts">
  // 导出主应用壳纯生产接线辅助（图片预览协议解析、快照后文件与基准同步、垂直分隔线跨仓会话拖动控制器），供生产组件与测试共用
  import {
    fetchTurretPreviewBytes,
    isTauriRuntime,
    type DiffBasis,
    type FileStatusEntry,
    type NativeWindowBridge,
    type PlatformTarget,
  } from '$lib/ipc';
  import type { VerticalSplitterKind } from '$stores/layout.svelte';
  import {
    isStagedStatus,
    isUnstagedStatus,
  } from './components/working-copy/FileList.svelte';
  import type {
    ImagePreviewReleaser,
    ImagePreviewRequestContext,
    ImagePreviewResolver,
    ResolvePreviewResult,
  } from './components/diff-viewer/ImageDiff.svelte';

  /** App.svelte 可选依赖注入属性（生产默认走 Tauri 运行时，测试环境可注入替身） */
  export interface AppProps {
    resolvePreview?: ImagePreviewResolver;
    releasePreview?: ImagePreviewReleaser;
    windowBridge?: NativeWindowBridge | null;
  }

  /** 垂直分隔线拖动会话作用域（绑定仓库与选择代次，防跨仓污染） */
  export interface VerticalDragScope {
    repoId: string | null;
    selectionGeneration: number;
  }

  /** 单次垂直分隔线拖动会话完整元数据 */
  export interface VerticalDragSessionMeta extends VerticalDragScope {
    splitter: VerticalSplitterKind;
    pointerId: number;
  }

  /** 垂直分隔线拖动取消原因 */
  export type VerticalDragCancelReason =
    | 'repo_switch'
    | 'blur'
    | 'pointercancel'
    | 'dispose';

  /** 垂直分隔线指针事件最小抽象 */
  export interface VerticalPointerEventLike {
    pointerId: number;
    clientX: number;
    button?: number;
    pointerType?: string;
    preventDefault?: () => void;
  }

  /** 窗口级事件目标最小抽象 */
  export interface VerticalWindowTargetLike {
    addEventListener(type: string, listener: (event: unknown) => void): void;
    removeEventListener(type: string, listener: (event: unknown) => void): void;
  }

  /** 垂直分隔线拖动控制器配置 */
  export interface VerticalSplitterDragControllerOptions {
    getScope: () => VerticalDragScope;
    getViewportWidth: () => number;
    getWindowTarget?: () => VerticalWindowTargetLike | null;
    onActiveSplitterChange?: (splitter: VerticalSplitterKind | null) => void;
    onDragDelta: (
      splitter: VerticalSplitterKind,
      deltaX: number,
      viewportWidth: number,
      session: VerticalDragSessionMeta,
    ) => void;
    onCommit: (session: VerticalDragSessionMeta) => void;
    onCancel?: (
      reason: VerticalDragCancelReason,
      session: VerticalDragSessionMeta,
    ) => void;
  }

  /** 垂直分隔线拖动控制器接口 */
  export interface VerticalSplitterDragController {
    readonly activeSplitter: VerticalSplitterKind | null;
    readonly activeSession: VerticalDragSessionMeta | null;
    start(splitter: VerticalSplitterKind, event: VerticalPointerEventLike): boolean;
    cancel(reason?: VerticalDragCancelReason): void;
    dispose(): void;
  }

  function isVerticalPointerEventPayload(
    value: unknown,
  ): value is VerticalPointerEventLike {
    if (value === null || typeof value !== 'object') {
      return false;
    }
    const pointerId: unknown = Reflect.get(value, 'pointerId');
    const clientX: unknown = Reflect.get(value, 'clientX');
    return (
      typeof pointerId === 'number' &&
      typeof clientX === 'number' &&
      Number.isFinite(clientX)
    );
  }

  function wrapVerticalWindow(win: Window): VerticalWindowTargetLike {
    return {
      addEventListener(type, listener) {
        win.addEventListener(type, listener);
      },
      removeEventListener(type, listener) {
        win.removeEventListener(type, listener);
      },
    };
  }

  /**
   * 创建带跨仓/代次/pointerId 严格隔离的三栏垂直分隔线拖动控制器（P0-04）：
   * - 切仓、窗口 blur、pointercancel 或组件卸载时立即取消会话且绝不提交；
   * - 指针松手提交前二次核对当前作用域匹配，彻底杜绝跨仓拖动污染。
   */
  export function createVerticalSplitterDragController(
    options: VerticalSplitterDragControllerOptions,
  ): VerticalSplitterDragController {
    let activeSession: VerticalDragSessionMeta | null = null;
    let lastClientX = 0;
    let moved = false;
    let detachListeners: (() => void) | null = null;

    function normalizeScope(scope: VerticalDragScope): VerticalDragScope {
      const repoId =
        typeof scope.repoId === 'string' && scope.repoId.trim().length > 0
          ? scope.repoId
          : null;
      const selectionGeneration =
        typeof scope.selectionGeneration === 'number' &&
        Number.isFinite(scope.selectionGeneration)
          ? scope.selectionGeneration
          : 0;
      return { repoId, selectionGeneration };
    }

    function isScopeMatching(session: VerticalDragSessionMeta): boolean {
      const current = normalizeScope(options.getScope());
      return (
        session.repoId === current.repoId &&
        session.selectionGeneration === current.selectionGeneration
      );
    }

    function cleanupListeners(): void {
      if (detachListeners !== null) {
        const detach = detachListeners;
        detachListeners = null;
        detach();
      }
      if (activeSession !== null) {
        activeSession = null;
        options.onActiveSplitterChange?.(null);
      }
    }

    function cancel(reason: VerticalDragCancelReason = 'repo_switch'): void {
      if (activeSession === null) {
        return;
      }
      const cancelled = { ...activeSession };
      moved = false;
      cleanupListeners();
      options.onCancel?.(reason, cancelled);
    }

    function start(
      splitter: VerticalSplitterKind,
      event: VerticalPointerEventLike,
    ): boolean {
      const isMouse = event.pointerType === undefined || event.pointerType === 'mouse';
      if (isMouse && event.button !== undefined && event.button !== 0) {
        return false;
      }
      if (activeSession !== null) {
        cancel('repo_switch');
      }

      event.preventDefault?.();

      const scope = normalizeScope(options.getScope());
      activeSession = {
        splitter,
        repoId: scope.repoId,
        selectionGeneration: scope.selectionGeneration,
        pointerId: event.pointerId,
      };
      lastClientX = event.clientX;
      moved = false;
      options.onActiveSplitterChange?.(splitter);

      const winTarget =
        options.getWindowTarget !== undefined
          ? options.getWindowTarget()
          : typeof window !== 'undefined'
            ? wrapVerticalWindow(window)
            : null;

      if (winTarget !== null) {
        const handleMove = (rawEvent: unknown): void => {
          if (activeSession === null || !isVerticalPointerEventPayload(rawEvent)) {
            return;
          }
          if (rawEvent.pointerId !== activeSession.pointerId) {
            return;
          }
          if (!isScopeMatching(activeSession)) {
            cancel('repo_switch');
            return;
          }
          const deltaX = rawEvent.clientX - lastClientX;
          if (deltaX === 0) {
            return;
          }
          lastClientX = rawEvent.clientX;
          moved = true;
          options.onDragDelta(
            activeSession.splitter,
            deltaX,
            options.getViewportWidth(),
            { ...activeSession },
          );
        };

        const handleUp = (rawEvent: unknown): void => {
          if (activeSession === null || !isVerticalPointerEventPayload(rawEvent)) {
            return;
          }
          if (rawEvent.pointerId !== activeSession.pointerId) {
            return;
          }
          if (!isScopeMatching(activeSession)) {
            cancel('repo_switch');
            return;
          }
          const sessionSnapshot: VerticalDragSessionMeta = { ...activeSession };
          const deltaX = rawEvent.clientX - lastClientX;
          if (deltaX !== 0) {
            lastClientX = rawEvent.clientX;
            moved = true;
            options.onDragDelta(
              sessionSnapshot.splitter,
              deltaX,
              options.getViewportWidth(),
              sessionSnapshot,
            );
          }
          const shouldCommit = moved;
          moved = false;
          cleanupListeners();
          if (shouldCommit && isScopeMatching(sessionSnapshot)) {
            options.onCommit(sessionSnapshot);
          }
        };

        const handleCancel = (rawEvent: unknown): void => {
          if (activeSession === null) {
            return;
          }
          if (
            isVerticalPointerEventPayload(rawEvent) &&
            rawEvent.pointerId !== activeSession.pointerId
          ) {
            return;
          }
          cancel('pointercancel');
        };

        const handleBlur = (): void => {
          if (activeSession === null) {
            return;
          }
          cancel('blur');
        };

        winTarget.addEventListener('pointermove', handleMove);
        winTarget.addEventListener('pointerup', handleUp);
        winTarget.addEventListener('pointercancel', handleCancel);
        winTarget.addEventListener('blur', handleBlur);

        detachListeners = () => {
          winTarget.removeEventListener('pointermove', handleMove);
          winTarget.removeEventListener('pointerup', handleUp);
          winTarget.removeEventListener('pointercancel', handleCancel);
          winTarget.removeEventListener('blur', handleBlur);
        };
      }

      return true;
    }

    function dispose(): void {
      if (activeSession !== null) {
        cancel('dispose');
      } else {
        cleanupListeners();
      }
    }

    return {
      get activeSplitter() {
        return activeSession?.splitter ?? null;
      },
      get activeSession() {
        return activeSession ? { ...activeSession } : null;
      },
      start,
      cancel,
      dispose,
    };
  }

  /**
   * 构造生产图片预览字节解析器（P0-01）：
   * - 在 Tauri 运行时（或测试注入 fetchImpl）经受限 turret-preview 协议拉取实际二进制字节与 Content-Type；
   * - 交由 ImageDiff.svelte 统一完成魔数/SVG 安全审计与 Blob URL 创建，绝不回传裸 blob: URL。
   */
  export function createProductionImagePreviewResolver(options?: {
    platform?: PlatformTarget;
    fetchImpl?: typeof fetch;
    fallbackResolver?: ImagePreviewResolver;
  }): ImagePreviewResolver {
    return async (
      ctx: ImagePreviewRequestContext,
    ): Promise<ResolvePreviewResult | null> => {
      if (options?.fallbackResolver !== undefined) {
        return await options.fallbackResolver(ctx);
      }
      if (!isTauriRuntime() && options?.fetchImpl === undefined) {
        return null;
      }
      const fetched = await fetchTurretPreviewBytes(
        {
          handle: ctx.previewHandle,
          repoId: ctx.repoId,
          basis: ctx.basis,
          stateVersion: ctx.stateVersion,
          indexVersion: ctx.indexVersion,
          side: ctx.side,
          fingerprint: ctx.fingerprint,
        },
        {
          platform: options?.platform,
          fetchImpl: options?.fetchImpl,
        },
      );
      return {
        bytes: fetched.bytes,
        contentType: fetched.contentType ?? undefined,
        metadata: {
          repoId: ctx.repoId,
          basis: ctx.basis,
          side: ctx.side,
          fingerprint: ctx.fingerprint,
          previewHandle: ctx.previewHandle,
          format: ctx.format,
          byteSize: fetched.bytes.byteLength,
        },
      };
    };
  }

  /**
   * 每次应用仓库快照后同步选中文件与 Diff 对比基准（P1-04）：
   * - 若选中文件仅在 Staged 侧存在改动，自动切换至 Staged；
   * - 若仅在 Unstaged 侧存在改动，自动切换至 Unstaged；
   * - 若双侧同时存在改动（半选），保留用户当前基准选择。
   */
  export function resolveFileAndDiffBasisAfterSnapshot(params: {
    files: readonly FileStatusEntry[];
    currentSelectedPath: string | null;
    currentBasis: DiffBasis;
    switchedRepo: boolean;
  }): { selectedPath: string | null; diffBasis: DiffBasis } {
    const { files, currentSelectedPath, currentBasis, switchedRepo } = params;

    let selectedPath: string | null;
    if (switchedRepo) {
      selectedPath = files[0]?.repoPath ?? null;
    } else if (
      currentSelectedPath !== null &&
      files.some((entry) => entry.repoPath === currentSelectedPath)
    ) {
      selectedPath = currentSelectedPath;
    } else {
      selectedPath = files[0]?.repoPath ?? null;
    }

    if (selectedPath === null) {
      return { selectedPath: null, diffBasis: currentBasis };
    }

    const entry = files.find((item) => item.repoPath === selectedPath) ?? null;
    if (entry === null) {
      return { selectedPath, diffBasis: currentBasis };
    }

    const hasStaged = isStagedStatus(entry.indexStatus);
    const hasUnstaged = isUnstagedStatus(entry.worktreeStatus);

    if (hasStaged && !hasUnstaged) {
      return { selectedPath, diffBasis: 'Staged' };
    }
    if (hasUnstaged && !hasStaged) {
      return { selectedPath, diffBasis: 'Unstaged' };
    }
    return { selectedPath, diffBasis: currentBasis };
  }
</script>

<script lang="ts">
  // Turret 生产主应用壳：Tower 经典三栏可调布局、10E/10F 全组件生产接线（Toolbar/Activity/Sidebar/WorkingCopySplit/StatusBanner/AiControls/Composer/FileList/DiffViewer/ImageDiff/MetadataDiff/Settings）、双端动作路由、原生窗口几何同步与后端事件订阅
  import { onDestroy, onMount, untrack } from 'svelte';
  import {
    PRODUCTION_NATIVE_MENU_ACTION_IDS,
    type FocusScope,
  } from '$lib/actions';
  import {
    IPC_COMMANDS,
    getNativeWindowBridge,
    invokeCommand,
    invokeRepoOperationExit,
    listenIpcEvent,
    normalizeCommandError,
    type CommitRequest,
    type LayoutSnapshot,
    type NativeMonitorInfo,
    type RepoOperationExitActionKind,
    type RepoSnapshot,
    type UnlistenFn,
  } from '$lib/ipc';
  import {
    PRODUCTION_DELIVERED_WAVES,
    actionsStore,
    registerProductionShellActions,
    type ProductionDiffViewMode,
  } from '$stores/actions.svelte';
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
  import {
    clampWindowToVisibleDisplays,
    computeVerticalSplitterAriaBounds,
    layoutStore,
    type VerticalSplitterAriaBounds,
  } from '$stores/layout.svelte';
  import { repoStore } from '$stores/repo.svelte';
  import {
    settingsStore,
    validateAiSettings,
    type AiSettingsState,
  } from '$stores/settings.svelte';
  import Sidebar from './components/sidebar/Sidebar.svelte';
  import Toolbar, {
    invokeRefreshRepoSnapshot,
    type ToolbarActivitySummary,
  } from './components/toolbar/Toolbar.svelte';
  import Activity, {
    createActivityController,
    invokeCancelBackendOperation,
    type ActivityControllerState,
  } from './components/toolbar/Activity.svelte';
  import WorkingCopySplit, {
    type WorkingCopyDragCancelReason,
    type WorkingCopyDragSessionMeta,
  } from './components/working-copy/WorkingCopySplit.svelte';
  import StatusBanner from './components/working-copy/StatusBanner.svelte';
  import AiControls from './components/working-copy/AiControls.svelte';
  import Composer from './components/working-copy/Composer.svelte';
  import FileList, {
    getStageablePaths,
    getUnstageablePaths,
  } from './components/working-copy/FileList.svelte';
  import DiffViewer, {
    type DiffSelectionTarget,
    type DiffViewMode,
  } from './components/diff-viewer/DiffViewer.svelte';
  import ImageDiff, {
    defaultReleaseImagePreview,
  } from './components/diff-viewer/ImageDiff.svelte';
  import MetadataDiff from './components/diff-viewer/MetadataDiff.svelte';
  import AiSettings from './components/settings/AiSettings.svelte';
  import GeneralSettings from './components/settings/GeneralSettings.svelte';

  let {
    resolvePreview,
    releasePreview,
    windowBridge,
  }: AppProps = $props();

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

  /** 原生窗口移动/缩放持久化防抖时间窗（毫秒） */
  const NATIVE_WINDOW_BOUNDS_DEBOUNCE_MS = 150;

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
  const defaultProductionPreviewResolver = createProductionImagePreviewResolver();

  let themeMode = $state<ThemeMode>('auto');
  let systemPrefersDark = $state<boolean>(false);
  let activeView = $state<'working_copy'>('working_copy');
  let activeShellNotice = $state<string | null>(null);
  let activityOpen = $state<boolean>(false);
  let settingsOpen = $state<boolean>(false);
  let settingsTab = $state<'ai' | 'general'>('ai');
  let selectedFilePath = $state<string | null>(null);
  let diffBasis = $state<DiffBasis>('Unstaged');
  let diffViewMode = $state<DiffViewMode>('unified');
  let ignoreWhitespace = $state<boolean>(false);
  let sidebarVisible = $state<boolean>(true);
  let activityStateTick = $state<number>(0);
  let workspaceColumnsEl = $state<HTMLDivElement | null>(null);
  let activeVerticalSplitter = $state<VerticalSplitterKind | null>(null);
  let writeOperationSeq = 0;

  // 原生桌面窗口几何同步内部状态（非 Tauri 环境自动保持静默降级）
  let isShellMounted = false;
  let currentWindowScaleFactor = 1;
  let isApplyingRestoredBounds = false;
  let isClosingNativeWindow = false;
  let nativeBoundsCommitTimer: ReturnType<typeof setTimeout> | null = null;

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

  const activeLayout = $derived(layoutStore.layout);

  const effectiveResolvePreview = $derived<ImagePreviewResolver>(
    resolvePreview ?? defaultProductionPreviewResolver,
  );

  const effectiveReleasePreview = $derived<ImagePreviewReleaser>(
    releasePreview ?? defaultReleaseImagePreview,
  );

  const leftCenterAria = $derived<VerticalSplitterAriaBounds>(
    computeVerticalSplitterAriaBounds(
      activeLayout,
      'left-center',
      layoutStore.viewportWidth,
    ),
  );

  const centerRightAria = $derived<VerticalSplitterAriaBounds>(
    computeVerticalSplitterAriaBounds(
      activeLayout,
      'center-right',
      layoutStore.viewportWidth,
    ),
  );

  const shellLayoutStyle = $derived(
    `--sidebar-ratio: ${activeLayout.sidebarRatio}; --middle-ratio: ${activeLayout.middleRatio}; --right-ratio: ${activeLayout.rightRatio}; --sidebar-width: ${activeLayout.sidebarWidth}px; --right-panel-width: ${activeLayout.rightPanelWidth}px; --working-copy-composer-ratio: ${activeLayout.workingCopyComposerRatio};`,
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

  /** 解析当前生效的原生窗口桥接（非 Tauri 运行时返回 null 安全降级） */
  function resolveActiveWindowBridge(): NativeWindowBridge | null {
    return windowBridge !== undefined ? windowBridge : getNativeWindowBridge();
  }

  function clearNativeBoundsCommitTimer(): void {
    if (nativeBoundsCommitTimer !== null) {
      clearTimeout(nativeBoundsCommitTimer);
      nativeBoundsCommitTimer = null;
    }
  }

  function scheduleNativeBoundsCommit(): void {
    clearNativeBoundsCommitTimer();
    const expectedRepoId = repoStore.activeRepoId;
    nativeBoundsCommitTimer = setTimeout(() => {
      nativeBoundsCommitTimer = null;
      if (!isShellMounted || isApplyingRestoredBounds) {
        return;
      }
      void layoutStore.commitLayout({ expectedRepoId });
    }, NATIVE_WINDOW_BOUNDS_DEBOUNCE_MS);
  }

  /** 将已恢复并按可见显示器钳位的窗口几何同步至原生 Tauri 窗口（非 Tauri 环境自动跳过） */
  async function applyRestoredBoundsToNativeWindow(
    bridge: NativeWindowBridge,
    snapshot: LayoutSnapshot,
    monitors: readonly NativeMonitorInfo[],
  ): Promise<void> {
    const clamped =
      monitors.length > 0
        ? clampWindowToVisibleDisplays(snapshot, monitors, {
            sourceScaleFactor: currentWindowScaleFactor,
          })
        : snapshot;
    isApplyingRestoredBounds = true;
    try {
      await bridge.applyGeometry({
        x: clamped.x,
        y: clamped.y,
        width: clamped.width,
        height: clamped.height,
      });
    } catch {
      // 平台窗口系统拒绝移动/调整尺寸时安全降级，不阻断布局恢复
    } finally {
      isApplyingRestoredBounds = false;
      layoutStore.setViewportWidth(resolveWorkspaceViewportWidth());
    }
  }

  /** 加载指定仓库布局，并在原生桌面运行时按显示器集合钳位后恢复窗口位置与尺寸（P0-02） */
  async function loadAndRestoreRepoLayout(repoId: string | null): Promise<void> {
    const bridge = resolveActiveWindowBridge();
    if (bridge === null) {
      await layoutStore.loadForRepo(repoId);
      if (isShellMounted && repoStore.activeRepoId === repoId) {
        layoutStore.setViewportWidth(resolveWorkspaceViewportWidth());
      }
      return;
    }

    const monitors = await bridge.listMonitors().catch(() => [] as NativeMonitorInfo[]);
    const loaded = await layoutStore.loadForRepo(repoId, {
      displays: monitors.length > 0 ? monitors : undefined,
      sourceScaleFactor: currentWindowScaleFactor,
    });
    if (!isShellMounted || repoStore.activeRepoId !== repoId) {
      return;
    }
    await applyRestoredBoundsToNativeWindow(bridge, loaded, monitors);
  }

  /** 解析当前三栏工作区可用视口宽度（优先容器实测宽度，回退窗口宽度与 layoutStore） */
  function resolveWorkspaceViewportWidth(): number {
    const containerWidth = workspaceColumnsEl?.clientWidth ?? 0;
    if (Number.isFinite(containerWidth) && containerWidth > 0) {
      return containerWidth;
    }
    if (
      typeof window !== 'undefined' &&
      Number.isFinite(window.innerWidth) &&
      window.innerWidth > 0
    ) {
      return window.innerWidth;
    }
    return layoutStore.viewportWidth;
  }

  const verticalDragController = createVerticalSplitterDragController({
    getScope: () => ({
      repoId: repoStore.activeRepoId,
      selectionGeneration: repoStore.selectionGeneration,
    }),
    getViewportWidth: () => resolveWorkspaceViewportWidth(),
    onActiveSplitterChange: (splitter) => {
      activeVerticalSplitter = splitter;
    },
    onDragDelta: (splitter, deltaX, viewportWidth, session) => {
      if (
        session.repoId !== repoStore.activeRepoId ||
        session.selectionGeneration !== repoStore.selectionGeneration
      ) {
        return;
      }
      layoutStore.dragVerticalSplitter(splitter, deltaX, viewportWidth);
    },
    onCommit: (session) => {
      if (
        session.repoId !== repoStore.activeRepoId ||
        session.selectionGeneration !== repoStore.selectionGeneration
      ) {
        return;
      }
      void layoutStore.commitLayout({ expectedRepoId: session.repoId });
    },
  });

  /** 启动左右垂直分隔条指针拖动（绑定 repoId + selectionGeneration + pointerId，防跨仓污染） */
  function handleVerticalSplitterPointerDown(
    splitter: VerticalSplitterKind,
    event: PointerEvent,
  ): void {
    verticalDragController.start(splitter, event);
  }

  /** 垂直分隔条键盘微调（ArrowLeft / ArrowRight 步进，Home / End 贴合实时 ARIA 边界并落盘） */
  function handleVerticalSplitterKeyDown(
    splitter: VerticalSplitterKind,
    event: KeyboardEvent,
  ): void {
    const viewport = resolveWorkspaceViewportWidth();
    const stepPx = event.shiftKey ? 40 : 16;
    const expectedRepoId = repoStore.activeRepoId;
    if (event.key === 'ArrowLeft') {
      event.preventDefault();
      layoutStore.dragVerticalSplitter(splitter, -stepPx, viewport);
      void layoutStore.commitLayout({ expectedRepoId });
    } else if (event.key === 'ArrowRight') {
      event.preventDefault();
      layoutStore.dragVerticalSplitter(splitter, stepPx, viewport);
      void layoutStore.commitLayout({ expectedRepoId });
    } else if (event.key === 'Home') {
      event.preventDefault();
      const minDelta = splitter === 'left-center' ? -viewport : viewport;
      layoutStore.dragVerticalSplitter(splitter, minDelta, viewport);
      void layoutStore.commitLayout({ expectedRepoId });
    } else if (event.key === 'End') {
      event.preventDefault();
      const maxDelta = splitter === 'left-center' ? viewport : -viewport;
      layoutStore.dragVerticalSplitter(splitter, maxDelta, viewport);
      void layoutStore.commitLayout({ expectedRepoId });
    }
  }

  /** 双击垂直分隔条重置三栏比例为默认比例并持久化 */
  function handleVerticalSplitterDoubleClick(): void {
    void layoutStore.resetColumnRatios({ commit: true });
  }

  /** Working Copy 上下分隔条拖动更新回调（校验会话作用域与当前活动仓库匹配） */
  function handleWorkingCopyRatioChange(
    nextRatio: number,
    session?: WorkingCopyDragSessionMeta,
  ): void {
    if (
      session !== undefined &&
      (session.repoId !== repoStore.activeRepoId ||
        session.selectionGeneration !== repoStore.selectionGeneration)
    ) {
      return;
    }
    layoutStore.setWorkingCopyComposerRatio(nextRatio, { commit: false });
  }

  /** Working Copy 上下分隔条提交落盘回调（提交前二次校验作用域匹配，防跨仓写入） */
  function handleWorkingCopyCommitRatio(
    finalRatio: number,
    session?: WorkingCopyDragSessionMeta,
  ): void {
    if (
      session !== undefined &&
      (session.repoId !== repoStore.activeRepoId ||
        session.selectionGeneration !== repoStore.selectionGeneration)
    ) {
      return;
    }
    layoutStore.setWorkingCopyComposerRatio(finalRatio, { commit: true });
  }

  /** Working Copy 拖动被失焦/pointercancel/切仓取消时清理未提交临时偏移，绝不触发跨仓写盘 */
  function handleWorkingCopyCancelDrag(
    reason: WorkingCopyDragCancelReason,
    session?: WorkingCopyDragSessionMeta,
    startRatio?: number,
  ): void {
    if (
      (reason === 'blur' || reason === 'pointercancel') &&
      startRatio !== undefined &&
      session !== undefined &&
      session.repoId === repoStore.activeRepoId &&
      session.selectionGeneration === repoStore.selectionGeneration &&
      Math.abs(layoutStore.layout.workingCopyComposerRatio - startRatio) > 1e-6
    ) {
      layoutStore.setWorkingCopyComposerRatio(startRatio, { commit: false });
    }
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

  /** 将最新仓库快照统一同步至 repoStore、focusStore、draftStore、layoutStore 与选中文件/Diff 基准（P1-04） */
  function syncStoresAfterSnapshotApplied(nextSnap: RepoSnapshot, switchedRepo: boolean): void {
    appFocusStore.syncFromRepoSnapshot(nextSnap, { isBusy: repoStore.isBusy });

    const syncedSelection = resolveFileAndDiffBasisAfterSnapshot({
      files: nextSnap.files,
      currentSelectedPath: selectedFilePath,
      currentBasis: diffBasis,
      switchedRepo,
    });
    selectedFilePath = syncedSelection.selectedPath;
    diffBasis = syncedSelection.diffBasis;

    if (switchedRepo) {
      verticalDragController.cancel('repo_switch');
      draftStore.resetForRepoSwitch(nextSnap.repoId, nextSnap.indexVersion);
      void loadAndRestoreRepoLayout(nextSnap.repoId);
    }
  }

  /** 执行进行中仓库操作出口（Continue / Skip / Abort）：接入后端真实 execute_operation_exit 与 Activity 任务追踪（P1-05） */
  async function runRepoOperationExit(
    action: RepoOperationExitActionKind,
  ): Promise<void> {
    const snap = repoStore.snapshot;
    if (!snap || snap.operationKind === 'None') {
      return;
    }
    if (action === 'continue' && !snap.allowedActions.canContinueOperation) {
      return;
    }
    if (
      action === 'skip' &&
      (snap.operationKind === 'Merging' || !snap.allowedActions.canSkipOperation)
    ) {
      return;
    }
    if (action === 'abort' && !snap.allowedActions.canAbortOperation) {
      return;
    }

    const targetRepoId = snap.repoId;
    const operationId = nextOperationId(`operation-${action}`);
    const labelMap: Record<RepoOperationExitActionKind, string> = {
      continue: 'Continue Operation',
      skip: 'Skip Operation Step',
      abort: 'Abort Operation',
    };
    const cancellable = action !== 'abort';

    const task = activityController.startTask({
      operationId,
      repoId: targetRepoId,
      title: `${labelMap[action]} (${snap.operationKind})`,
      operationType: 'operation_exit',
      cancellable,
      backendCancellable: cancellable,
      onCancel: cancellable
        ? () => invokeCancelBackendOperation(operationId, targetRepoId)
        : undefined,
      select: false,
    });

    repoStore.setBusy(true);
    try {
      await invokeRepoOperationExit({
        repoId: targetRepoId,
        action,
        operationId,
        expectedStateVersion: snap.stateVersion,
        expectedIndexVersion: snap.indexVersion,
      });
      const rescanned = await rescanRepoSnapshot(targetRepoId);
      activityController.completeTask(task.taskId, {
        message: `${labelMap[action]} 完成 (state v${rescanned.stateVersion})`,
      });
    } catch (err) {
      const normalized = normalizeCommandError(err);
      if (normalized.code === 'Cancelled') {
        let rescannedVersion: number | null = normalized.latestStateVersion ?? null;
        try {
          const rescanned = await rescanRepoSnapshot(targetRepoId);
          rescannedVersion = rescanned.stateVersion;
        } catch {
          // 重扫失败不阻断已取消终态收口
        }
        activityController.markCancelled(task.taskId, {
          stateVersion: rescannedVersion,
        });
      } else {
        repoStore.setError(normalized);
        activityController.failTask(task.taskId, normalized);
      }
      throw normalized;
    } finally {
      repoStore.setBusy(false);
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

  // 切仓或仓库选择代次变化时立即取消进行中的垂直分隔线拖动会话（P0-04）
  $effect(() => {
    void repoStore.activeRepoId;
    void repoStore.selectionGeneration;
    untrack(() => {
      verticalDragController.cancel('repo_switch');
    });
  });

  // 侧边栏折叠切换时取消进行中的垂直分隔线拖动，避免隐藏分隔线仍持有监听
  $effect(() => {
    void sidebarVisible;
    untrack(() => {
      verticalDragController.cancel('dispose');
    });
  });

  onDestroy(() => {
    isShellMounted = false;
    clearNativeBoundsCommitTimer();
    verticalDragController.dispose();
    activityController.dispose();
  });

  onMount(() => {
    isShellMounted = true;
    syncFocusFromDom();

    const handleWindowResize = (): void => {
      layoutStore.setViewportWidth(resolveWorkspaceViewportWidth());
    };
    const handleBeforeUnload = (): void => {
      clearNativeBoundsCommitTimer();
      void layoutStore.flush();
    };
    if (typeof window !== 'undefined') {
      handleWindowResize();
      window.addEventListener('resize', handleWindowResize);
      window.addEventListener('beforeunload', handleBeforeUnload);
    }

    let mediaQuery: MediaQueryList | null = null;
    const handleColorSchemeChange = (event: MediaQueryListEvent): void => {
      systemPrefersDark = event.matches;
    };
    if (typeof window !== 'undefined' && typeof window.matchMedia === 'function') {
      mediaQuery = window.matchMedia('(prefers-color-scheme: dark)');
      systemPrefersDark = mediaQuery.matches;
      mediaQuery.addEventListener?.('change', handleColorSchemeChange);
    }

    const flushAndCloseNativeWindow = async (forceDestroy: boolean): Promise<void> => {
      const bridge = resolveActiveWindowBridge();
      clearNativeBoundsCommitTimer();
      verticalDragController.cancel('dispose');
      try {
        await layoutStore.flush();
      } catch {
        // 落盘异常时不阻断关闭流程
      }
      if (bridge === null) {
        return;
      }
      if (forceDestroy) {
        await bridge.destroy().catch(() => bridge.close().catch(() => {}));
      } else {
        await bridge.close().catch(() => {});
      }
    };

    // 统一经生产注册链路绑定全部已交付主壳动作（零空处理器，供 a14 同源校验）
    const actionRegistration = registerProductionShellActions(
      actionsStore,
      {
        getActiveView: () => activeView,
        setActiveView: (view) => {
          activeView = view;
        },
        getDiffViewMode: (): ProductionDiffViewMode => diffViewMode,
        setDiffViewMode: (mode) => {
          diffViewMode = mode;
        },
        getIgnoreWhitespace: () => ignoreWhitespace,
        setIgnoreWhitespace: (next) => {
          ignoreWhitespace = next;
        },
        getSidebarVisible: () => sidebarVisible,
        setSidebarVisible: (visible) => {
          sidebarVisible = visible;
        },
        getSettingsOpen: () => settingsOpen,
        setSettingsOpen: (open) => {
          settingsOpen = open;
        },
        getShellNotice: () => activeShellNotice,
        setShellNotice: (notice) => {
          activeShellNotice = notice;
        },
      },
      {
        onStageAll: async () => {
          const snap = repoStore.snapshot;
          if (!snap) {
            return;
          }
          const paths = getStageablePaths(snap.files);
          if (paths.length > 0) {
            await runStageOrUnstagePaths('stage', paths);
          }
        },
        onUnstageAll: async () => {
          const snap = repoStore.snapshot;
          if (!snap) {
            return;
          }
          const paths = getUnstageablePaths(snap.files);
          if (paths.length > 0) {
            await runStageOrUnstagePaths('unstage', paths);
          }
        },
        onToggleStageSelected: async () => {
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
        },
        onCommit: async () => {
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
        },
        onOperationContinue: async () => {
          await runRepoOperationExit('continue');
        },
        onOperationSkip: async () => {
          await runRepoOperationExit('skip');
        },
        onOperationAbort: async () => {
          await runRepoOperationExit('abort');
        },
        onMinimizeWindow: async () => {
          const bridge = resolveActiveWindowBridge();
          if (bridge !== null) {
            await bridge.minimize().catch(() => {});
          }
        },
        onCloseWindow: async () => {
          await flushAndCloseNativeWindow(false);
        },
        onQuitApp: async () => {
          await flushAndCloseNativeWindow(true);
        },
      },
    );

    let mounted = true;
    const nativeWindowUnlistens: UnlistenFn[] = [];
    const registerNativeUnlisten = (unlisten: UnlistenFn): void => {
      if (!mounted) {
        try {
          unlisten();
        } catch {
          // 忽略卸载后的单次解绑异常
        }
        return;
      }
      nativeWindowUnlistens.push(unlisten);
    };

    // P0-02：在 Tauri 原生桌面运行时接入窗口几何读取、resize/move/scale 监听与关闭前 flush 冲刷
    const activeBridge = resolveActiveWindowBridge();
    if (activeBridge !== null) {
      void activeBridge
        .readGeometry()
        .then((geom) => {
          if (!mounted || geom === null) {
            return;
          }
          currentWindowScaleFactor = geom.scaleFactor;
          layoutStore.setViewportWidth(resolveWorkspaceViewportWidth());
        })
        .catch(() => {
          // 非 Tauri 或权限受限时静默降级
        });

      void activeBridge
        .onResized(({ width, height, scaleFactor }) => {
          if (!mounted) {
            return;
          }
          currentWindowScaleFactor = scaleFactor;
          layoutStore.setViewportWidth(resolveWorkspaceViewportWidth());
          if (isApplyingRestoredBounds) {
            return;
          }
          layoutStore.setWindowBounds({ width, height }, { commit: false });
          scheduleNativeBoundsCommit();
        })
        .then(registerNativeUnlisten)
        .catch(() => {});

      void activeBridge
        .onMoved(({ x, y, scaleFactor }) => {
          if (!mounted || isApplyingRestoredBounds) {
            return;
          }
          currentWindowScaleFactor = scaleFactor;
          layoutStore.setWindowBounds({ x, y }, { commit: false });
          void activeBridge
            .readGeometry()
            .then((geom) => {
              if (
                !mounted ||
                isApplyingRestoredBounds ||
                geom === null ||
                geom.displayId === layoutStore.layout.displayId
              ) {
                return;
              }
              layoutStore.setWindowBounds({ displayId: geom.displayId }, { commit: false });
            })
            .catch(() => {});
          scheduleNativeBoundsCommit();
        })
        .then(registerNativeUnlisten)
        .catch(() => {});

      void activeBridge
        .onScaleChanged(({ scaleFactor, width, height }) => {
          if (!mounted) {
            return;
          }
          const prevScale = currentWindowScaleFactor;
          currentWindowScaleFactor = scaleFactor;
          if (isApplyingRestoredBounds) {
            return;
          }
          void activeBridge
            .listMonitors()
            .then((monitors) => {
              if (!mounted || isApplyingRestoredBounds) {
                return;
              }
              if (monitors.length > 0) {
                layoutStore.applyDisplays(monitors, {
                  sourceScaleFactor: prevScale,
                  commit: false,
                });
              }
              layoutStore.setWindowBounds(
                { width, height },
                {
                  displays: monitors.length > 0 ? monitors : undefined,
                  sourceScaleFactor: scaleFactor,
                  commit: false,
                },
              );
              layoutStore.setViewportWidth(resolveWorkspaceViewportWidth());
              scheduleNativeBoundsCommit();
            })
            .catch(() => {
              if (!mounted || isApplyingRestoredBounds) {
                return;
              }
              layoutStore.setWindowBounds({ width, height }, { commit: false });
              scheduleNativeBoundsCommit();
            });
        })
        .then(registerNativeUnlisten)
        .catch(() => {});

      void activeBridge
        .onCloseRequested(async (event) => {
          if (isClosingNativeWindow) {
            return;
          }
          event.preventDefault();
          isClosingNativeWindow = true;
          clearNativeBoundsCommitTimer();
          verticalDragController.cancel('dispose');
          try {
            const liveGeom = await activeBridge.readGeometry().catch(() => null);
            if (liveGeom !== null) {
              const monitors = await activeBridge
                .listMonitors()
                .catch(() => [] as NativeMonitorInfo[]);
              layoutStore.setWindowBounds(
                {
                  displayId: liveGeom.displayId,
                  x: liveGeom.x,
                  y: liveGeom.y,
                  width: liveGeom.width,
                  height: liveGeom.height,
                },
                {
                  displays: monitors.length > 0 ? monitors : undefined,
                  sourceScaleFactor: liveGeom.scaleFactor,
                  commit: false,
                },
              );
            }
            await layoutStore.flush();
          } catch {
            // 落盘异常时不阻断关闭窗口
          }
          try {
            await activeBridge.destroy();
          } catch {
            isClosingNativeWindow = false;
            await activeBridge.close().catch(() => {});
          }
        })
        .then(registerNativeUnlisten)
        .catch(() => {});
    }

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

    void repoStore.bootstrapApp().finally(() => {
      if (mounted && repoStore.activeRepoId === null) {
        void loadAndRestoreRepoLayout(null);
      }
    });
    void settingsStore.load().then(() => {
      if (mounted) {
        void syncAiRuntimeConfigToBackend(settingsStore.ai);
      }
    });

    return () => {
      mounted = false;
      isShellMounted = false;
      clearNativeBoundsCommitTimer();
      verticalDragController.dispose();
      if (typeof window !== 'undefined') {
        window.removeEventListener('resize', handleWindowResize);
        window.removeEventListener('beforeunload', handleBeforeUnload);
      }
      mediaQuery?.removeEventListener?.('change', handleColorSchemeChange);
      unlistenSnapshotBroadcast?.();
      unlistenSnapshotBroadcast = null;
      for (const unlisten of nativeWindowUnlistens) {
        try {
          unlisten();
        } catch {
          // 忽略单次解绑异常
        }
      }
      nativeWindowUnlistens.length = 0;
      actionRegistration.dispose();
    };
  });
</script>

<svelte:window
  onkeydown={handleGlobalKeyDown}
  onfocusin={syncFocusFromDom}
  onfocusout={syncFocusFromDom}
/>

<div
  class="turret-shell"
  style={shellLayoutStyle}
  data-diff-view-mode={diffViewMode}
  data-sidebar-visible={sidebarVisible ? 'true' : 'false'}
>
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
  <div
    class="workspace-columns"
    data-testid="workspace-columns"
    data-sidebar-visible={sidebarVisible ? 'true' : 'false'}
    bind:this={workspaceColumnsEl}
  >
    {#if sidebarVisible}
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

      <!-- 左-中栏垂直可调分隔线（拖动实时更新、释放落盘、键盘微调与动态 ARIA 边界同步） -->
      <div
        class={[
          'splitter-vertical',
          activeVerticalSplitter === 'left-center' && 'splitter-vertical-active',
        ]}
        data-testid="splitter-left-center"
        role="separator"
        aria-orientation="vertical"
        aria-label="左侧栏与中栏分隔线"
        aria-valuenow={leftCenterAria.valueNow}
        aria-valuemin={leftCenterAria.valueMin}
        aria-valuemax={leftCenterAria.valueMax}
        tabindex="0"
        onpointerdown={(event) => handleVerticalSplitterPointerDown('left-center', event)}
        onkeydown={(event) => handleVerticalSplitterKeyDown('left-center', event)}
        ondblclick={handleVerticalSplitterDoubleClick}
      ></div>
    {/if}

    <!-- 中栏：Working Copy 垂直分栏（由 WorkingCopySplit 管理上下可调比例与跨仓会话隔离） -->
    <main
      class="center-column"
      data-testid="center-slot"
      data-focus-scope="working_copy"
    >
      <div class="working-copy-split" data-testid="working-copy-split">
        <WorkingCopySplit
          ratio={activeLayout.workingCopyComposerRatio}
          repoId={repoStore.activeRepoId}
          selectionGeneration={repoStore.selectionGeneration}
          onRatioChange={handleWorkingCopyRatioChange}
          onCommitRatio={handleWorkingCopyCommitRatio}
          onCancelDrag={handleWorkingCopyCancelDrag}
        >
          {#snippet banner()}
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
                  onContinueOperation={() => runRepoOperationExit('continue')}
                  onSkipOperation={() => runRepoOperationExit('skip')}
                  onAbortOperation={() => runRepoOperationExit('abort')}
                  onRetryError={async () => {
                    if (repoStore.activeRepoId !== null) {
                      await rescanRepoSnapshot(repoStore.activeRepoId);
                    }
                  }}
                  onDismissError={() => repoStore.setError(null)}
                />
              {:else}
                <span class="muted-text">
                  Working Copy — Open a local repository to inspect status.
                </span>
              {/if}
            </section>
          {/snippet}

          {#snippet composer()}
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
          {/snippet}

          {#snippet splitterGrip()}
            <span
              class="splitter-grip"
              data-testid="splitter-working-copy"
              aria-hidden="true"
            ></span>
          {/snippet}

          {#snippet files()}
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
          {/snippet}
        </WorkingCopySplit>
      </div>
    </main>

    <!-- 中-右栏垂直可调分隔线（拖动实时更新、释放落盘、键盘微调与动态 ARIA 边界同步） -->
    <div
      class={[
        'splitter-vertical',
        activeVerticalSplitter === 'center-right' && 'splitter-vertical-active',
      ]}
      data-testid="splitter-center-right"
      role="separator"
      aria-orientation="vertical"
      aria-label="中栏与右栏分隔线"
      aria-valuenow={centerRightAria.valueNow}
      aria-valuemin={centerRightAria.valueMin}
      aria-valuemax={centerRightAria.valueMax}
      tabindex="0"
      onpointerdown={(event) => handleVerticalSplitterPointerDown('center-right', event)}
      onkeydown={(event) => handleVerticalSplitterKeyDown('center-right', event)}
      ondblclick={handleVerticalSplitterDoubleClick}
    ></div>

    <!-- 右栏：正式接入 DiffViewer + ImageDiff（经 turret-preview 协议解析实际字节与审计） / MetadataDiff 与 Bootstrap 状态概览 -->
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
            viewMode={diffViewMode}
            ignoreWhitespace={ignoreWhitespace}
            theme={resolvedDiffTheme}
            resolvePreview={effectiveResolvePreview}
            releasePreview={effectiveReleasePreview}
            onBasisChange={(nextBasis) => {
              diffBasis = nextBasis;
            }}
            onViewModeChange={(nextMode) => {
              diffViewMode = nextMode;
              actionsStore.setChecked('view.diff_unified', nextMode === 'unified');
              actionsStore.setChecked('view.diff_split', nextMode === 'split');
            }}
            onIgnoreWhitespaceChange={(nextIgnore) => {
              ignoreWhitespace = nextIgnore;
              actionsStore.setChecked('view.ignore_whitespace', nextIgnore);
            }}
          >
            {#snippet imageSlot(imageDiff)}
              <ImageDiff
                diff={imageDiff}
                resolvePreview={effectiveResolvePreview}
                releasePreview={effectiveReleasePreview}
              />
            {/snippet}
            {#snippet metadataSlot(metadataDiff)}
              <MetadataDiff diff={metadataDiff} />
            {/snippet}
          </DiffViewer>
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
    position: relative;
    width: var(--splitter-size);
    background: var(--splitter-color);
    flex-shrink: 0;
    cursor: col-resize;
    touch-action: none;
    z-index: 2;
  }

  .splitter-vertical::after {
    content: '';
    position: absolute;
    top: 0;
    bottom: 0;
    left: calc(var(--splitter-hit-area) * -0.5);
    right: calc(var(--splitter-hit-area) * -0.5);
  }

  .splitter-vertical:hover,
  .splitter-vertical:focus-visible,
  .splitter-vertical-active {
    background: var(--splitter-hover-color);
    outline: none;
  }

  .splitter-vertical:focus-visible {
    box-shadow: var(--focus-ring);
  }

  .splitter-grip {
    display: block;
    width: var(--splitter-grip-length);
    height: var(--splitter-grip-thickness);
    border-radius: var(--radius-pill);
    background: var(--border-strong);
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
    flex: 1;
    height: 100%;
    min-height: 0;
    padding: var(--space-2);
    display: flex;
    flex-direction: column;
    gap: var(--space-2);
    background: var(--bg-panel);
    overflow-y: auto;
    box-sizing: border-box;
  }

  .file-list-slot {
    flex: 1;
    height: 100%;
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
