// 主壳原生窗口几何同步、仓库布局恢复与三栏/Working Copy 分隔条交互控制（10F P0-02 / P0-04 / P1-08）。
import {
  getNativeWindowBridge,
  type LayoutSnapshot,
  type NativeMonitorInfo,
  type NativeWindowBridge,
} from '$lib/ipc';
import { layoutStore } from '$stores/layout.svelte';
import { repoStore } from '$stores/repo.svelte';
import {
  createVerticalSplitterDragController,
  type VerticalSplitterDragController,
} from './vertical-splitter';
import type { VerticalSplitterKind } from '$stores/layout.svelte';

/** Working Copy 上下拖动会话作用域 */
export interface WorkingCopyDragSessionMeta {
  repoId: string | null;
  selectionGeneration: number;
  pointerId: number;
}

/** Working Copy 拖动取消原因 */
export type WorkingCopyDragCancelReason =
  | 'repo_switch'
  | 'blur'
  | 'pointercancel'
  | 'escape'
  | 'dispose';

/** 原生窗口布局控制器显式依赖 */
export interface NativeLayoutControllerDeps {
  getWindowBridge: () => NativeWindowBridge | null | undefined;
  isShellMounted: () => boolean;
  getWorkspaceColumnsEl: () => HTMLDivElement | null;
  setActiveVerticalSplitter: (splitter: VerticalSplitterKind | null) => void;
}

/** 原生窗口移动/缩放持久化防抖时间窗（毫秒） */
const NATIVE_WINDOW_BOUNDS_DEBOUNCE_MS = 150;

/** 创建原生窗口几何与分隔条布局控制器 */
export function createNativeLayoutController(deps: NativeLayoutControllerDeps) {
  let isApplyingRestoredBounds = false;
  let nativeBoundsCommitTimer: ReturnType<typeof setTimeout> | null = null;

  /** 解析当前三栏工作区可用视口宽度（优先容器实测宽度，回退窗口宽度与 layoutStore） */
  function resolveWorkspaceViewportWidth(): number {
    const containerWidth = deps.getWorkspaceColumnsEl()?.clientWidth ?? 0;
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

  /** 解析当前生效的原生窗口桥接（非 Tauri 运行时返回 null 安全降级） */
  function resolveActiveWindowBridge(): NativeWindowBridge | null {
    const bridge = deps.getWindowBridge();
    return bridge !== undefined ? bridge : getNativeWindowBridge();
  }

  function clearNativeBoundsCommitTimer(): void {
    if (nativeBoundsCommitTimer !== null) {
      clearTimeout(nativeBoundsCommitTimer);
      nativeBoundsCommitTimer = null;
    }
  }

  /** 同时校验 repoStore 与 layoutStore 是否处于同一目标 (repoId, selectionEpoch) 作用域（10F P0-04） */
  function isCurrentRepoAndLayoutScope(
    expectedRepoId: string | null,
    expectedEpoch: number,
  ): boolean {
    return (
      deps.isShellMounted() &&
      repoStore.activeRepoId === expectedRepoId &&
      repoStore.selectionGeneration === expectedEpoch &&
      layoutStore.matchesScope(expectedRepoId, expectedEpoch)
    );
  }

  function scheduleNativeBoundsCommit(): void {
    clearNativeBoundsCommitTimer();
    const expectedRepoId = repoStore.activeRepoId;
    const expectedEpoch = repoStore.selectionGeneration;
    nativeBoundsCommitTimer = setTimeout(() => {
      nativeBoundsCommitTimer = null;
      if (
        isApplyingRestoredBounds ||
        !isCurrentRepoAndLayoutScope(expectedRepoId, expectedEpoch)
      ) {
        return;
      }
      void layoutStore.commitLayout({
        expectedRepoId,
        expectedSelectionEpoch: expectedEpoch,
      });
    }, NATIVE_WINDOW_BOUNDS_DEBOUNCE_MS);
  }

  /**
   * 将已完成唯一一次 DPI 缩放与钳位的窗口几何同步至原生 Tauri 窗口（10F P0-02 / P0-04）：
   * - 严禁在此处再次调用 clampWindowToVisibleDisplays 造成不同 DPI 下重复缩放；
   * - applyGeometry 完成后先读取实际窗口/容器视口尺寸，再按实际视口恢复三栏比例与 Working Copy 上下分栏比例。
   */
  async function applyRestoredBoundsToNativeWindow(
    bridge: NativeWindowBridge,
    restoredSnapshot: LayoutSnapshot,
    targetRepoId: string | null,
    targetSelectionEpoch: number,
  ): Promise<void> {
    if (!isCurrentRepoAndLayoutScope(targetRepoId, targetSelectionEpoch)) {
      return;
    }

    const restoredRatios = {
      sidebarRatio: restoredSnapshot.sidebarRatio,
      middleRatio: restoredSnapshot.middleRatio,
      rightRatio: restoredSnapshot.rightRatio,
      workingCopyComposerRatio: restoredSnapshot.workingCopyComposerRatio,
    };

    isApplyingRestoredBounds = true;
    try {
      await bridge.applyGeometry({
        x: restoredSnapshot.x,
        y: restoredSnapshot.y,
        width: restoredSnapshot.width,
        height: restoredSnapshot.height,
      });
    } catch {
      // 平台窗口系统拒绝移动/调整尺寸时安全降级，不阻断布局恢复
    } finally {
      isApplyingRestoredBounds = false;
    }

    if (!isCurrentRepoAndLayoutScope(targetRepoId, targetSelectionEpoch)) {
      return;
    }

    const actualGeom = await bridge.readGeometry().catch(() => null);
    if (!isCurrentRepoAndLayoutScope(targetRepoId, targetSelectionEpoch)) {
      return;
    }

    const containerWidth = deps.getWorkspaceColumnsEl()?.clientWidth ?? 0;
    const actualViewportWidth =
      Number.isFinite(containerWidth) && containerWidth > 0
        ? containerWidth
        : actualGeom !== null &&
            Number.isFinite(actualGeom.width) &&
            actualGeom.width > 0
          ? actualGeom.width
          : resolveWorkspaceViewportWidth();

    layoutStore.reconcileRestoredViewport(actualViewportWidth, restoredRatios, {
      expectedRepoId: targetRepoId,
      expectedSelectionEpoch: targetSelectionEpoch,
    });
  }

  /**
   * 加载指定仓库布局并恢复原生窗口几何与分栏比例（10F P0-02 / P0-04）：
   * - 在第一次 await windowBridge.listMonitors() 之前立即同步切换并冻结 layoutStore 作用域；
   * - 每次异步回调均双重校验 repoStore 与 layoutStore 的 (repoId, selectionEpoch)；
   * - DPI 缩放与可见屏钳位仅由 layoutStore.loadForRepo 执行唯一一次。
   */
  async function loadAndRestoreRepoLayout(
    repoId: string | null,
    targetSelectionEpoch: number = repoStore.selectionGeneration,
  ): Promise<void> {
    if (
      !deps.isShellMounted() ||
      repoStore.activeRepoId !== repoId ||
      repoStore.selectionGeneration !== targetSelectionEpoch
    ) {
      return;
    }

    // 在任何 await 之前同步取消拖动、清理旧防抖定时器并冻结目标布局作用域
    clearNativeBoundsCommitTimer();
    verticalDragController.cancel('repo_switch');
    const boundEpoch = layoutStore.bindRepoScope(repoId, {
      selectionEpoch: targetSelectionEpoch,
    });

    const bridge = resolveActiveWindowBridge();
    if (bridge === null) {
      const loaded = await layoutStore.loadForRepo(repoId, {
        selectionEpoch: boundEpoch,
      });
      if (
        !isCurrentRepoAndLayoutScope(repoId, boundEpoch) ||
        layoutStore.isWritePaused
      ) {
        return;
      }
      layoutStore.reconcileRestoredViewport(
        resolveWorkspaceViewportWidth(),
        {
          sidebarRatio: loaded.sidebarRatio,
          middleRatio: loaded.middleRatio,
          rightRatio: loaded.rightRatio,
          workingCopyComposerRatio: loaded.workingCopyComposerRatio,
        },
        {
          expectedRepoId: repoId,
          expectedSelectionEpoch: boundEpoch,
        },
      );
      return;
    }

    const monitors = await bridge.listMonitors().catch(() => [] as NativeMonitorInfo[]);
    if (!isCurrentRepoAndLayoutScope(repoId, boundEpoch)) {
      return;
    }

    // 10I P1-08：快照未记录来源 DPI 时，不再将当前窗口 DPI 冒充为快照源 DPI 做缩放，保持逻辑尺寸不变
    const loaded = await layoutStore.loadForRepo(repoId, {
      displays: monitors.length > 0 ? monitors : undefined,
      selectionEpoch: boundEpoch,
    });
    if (
      !isCurrentRepoAndLayoutScope(repoId, boundEpoch) ||
      layoutStore.isWritePaused
    ) {
      return;
    }

    await applyRestoredBoundsToNativeWindow(bridge, loaded, repoId, boundEpoch);
  }

  const verticalDragController: VerticalSplitterDragController =
    createVerticalSplitterDragController({
      getScope: () => ({
        repoId: repoStore.activeRepoId,
        selectionGeneration: repoStore.selectionGeneration,
      }),
      getViewportWidth: () => resolveWorkspaceViewportWidth(),
      onActiveSplitterChange: (splitter) => {
        deps.setActiveVerticalSplitter(splitter);
      },
      onDragDelta: (splitter, deltaX, viewportWidth, session) => {
        if (!isCurrentRepoAndLayoutScope(session.repoId, session.selectionGeneration)) {
          return;
        }
        layoutStore.dragVerticalSplitter(splitter, deltaX, viewportWidth);
      },
      onCommit: (session) => {
        if (!isCurrentRepoAndLayoutScope(session.repoId, session.selectionGeneration)) {
          return;
        }
        void layoutStore.commitLayout({
          expectedRepoId: session.repoId,
          expectedSelectionEpoch: session.selectionGeneration,
        });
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
    const expectedSelectionEpoch = repoStore.selectionGeneration;
    if (!isCurrentRepoAndLayoutScope(expectedRepoId, expectedSelectionEpoch)) {
      return;
    }
    if (event.key === 'ArrowLeft') {
      event.preventDefault();
      layoutStore.dragVerticalSplitter(splitter, -stepPx, viewport);
      void layoutStore.commitLayout({ expectedRepoId, expectedSelectionEpoch });
    } else if (event.key === 'ArrowRight') {
      event.preventDefault();
      layoutStore.dragVerticalSplitter(splitter, stepPx, viewport);
      void layoutStore.commitLayout({ expectedRepoId, expectedSelectionEpoch });
    } else if (event.key === 'Home') {
      event.preventDefault();
      const minDelta = splitter === 'left-center' ? -viewport : viewport;
      layoutStore.dragVerticalSplitter(splitter, minDelta, viewport);
      void layoutStore.commitLayout({ expectedRepoId, expectedSelectionEpoch });
    } else if (event.key === 'End') {
      event.preventDefault();
      const maxDelta = splitter === 'left-center' ? viewport : -viewport;
      layoutStore.dragVerticalSplitter(splitter, maxDelta, viewport);
      void layoutStore.commitLayout({ expectedRepoId, expectedSelectionEpoch });
    }
  }

  /** 双击垂直分隔条重置三栏比例为默认比例并持久化 */
  function handleVerticalSplitterDoubleClick(): void {
    if (!isCurrentRepoAndLayoutScope(repoStore.activeRepoId, repoStore.selectionGeneration)) {
      return;
    }
    void layoutStore.resetColumnRatios({ commit: true });
  }

  /** Working Copy 上下分隔条拖动更新回调（活跃指针拖动仅由分隔容器内部实时预览，避免提前写脏持久化状态导致取消后误保存） */
  function handleWorkingCopyRatioChange(
    nextRatio: number,
    session?: WorkingCopyDragSessionMeta,
  ): void {
    if (
      session !== undefined &&
      !isCurrentRepoAndLayoutScope(session.repoId, session.selectionGeneration)
    ) {
      return;
    }
    // 活跃指针拖拽（pointerId >= 0）的实时渲染由 WorkingCopySplit 本地 overrideRatio 驱动；
    // 仅松手提交、键盘调节（pointerId === -1）或双击重置才写入持久化布局，确保取消拖拽零脏标记
    if (session !== undefined && session.pointerId >= 0) {
      return;
    }
    layoutStore.setWorkingCopyComposerRatio(nextRatio, { commit: false });
  }

  /** Working Copy 上下分隔条提交落盘回调（提交前双重校验 repoStore 与 layoutStore 作用域匹配，防跨仓写入） */
  function handleWorkingCopyCommitRatio(
    finalRatio: number,
    session?: WorkingCopyDragSessionMeta,
  ): void {
    if (
      session !== undefined &&
      !isCurrentRepoAndLayoutScope(session.repoId, session.selectionGeneration)
    ) {
      return;
    }
    layoutStore.setWorkingCopyComposerRatio(finalRatio, { commit: true });
  }

  /**
   * Working Copy 拖动被失焦/pointercancel/Escape/切仓取消时的回调（P2-01）：
   * - 活跃指针拖拽预览完全由 WorkingCopySplit 本地 overrideRatio 驱动，拖拽期间从未写脏 layoutStore；
   * - 因此取消时仅由组件清理本地 overrideRatio，绝不向 layoutStore 回写旧 startRatio，
   *   避免在仓库布局异步恢复完成后按 Escape/blur/pointercancel 覆盖最新持久化比例。
   */
  function handleWorkingCopyCancelDrag(
    _reason: WorkingCopyDragCancelReason,
    _session?: WorkingCopyDragSessionMeta,
    _startRatio?: number,
  ): void {
    // 保留空实现以兼容组件契约，禁止向 layoutStore 回写旧比例
  }

  return {
    verticalDragController,
    resolveActiveWindowBridge,
    clearNativeBoundsCommitTimer,
    isCurrentRepoAndLayoutScope,
    scheduleNativeBoundsCommit,
    loadAndRestoreRepoLayout,
    resolveWorkspaceViewportWidth,
    handleVerticalSplitterPointerDown,
    handleVerticalSplitterKeyDown,
    handleVerticalSplitterDoubleClick,
    handleWorkingCopyRatioChange,
    handleWorkingCopyCommitRatio,
    handleWorkingCopyCancelDrag,
    isApplyingRestoredBounds: () => isApplyingRestoredBounds,
  };
}

export type NativeLayoutController = ReturnType<typeof createNativeLayoutController>;
export type { VerticalSplitterKind };
