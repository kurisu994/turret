// 原生桌面窗口生命周期接线：关闭协调、几何读取、resize/move/scale 监听与布局落盘（10F P0-02 / 11A P1-06 / 11D P1-07）。
import {
  type NativeFileDropEvent,
  type NativeMonitorInfo,
  type NativeWindowBridge,
  type UnlistenFn,
} from '$lib/ipc';
import { layoutStore } from '$stores/layout.svelte';
import { repoStore } from '$stores/repo.svelte';
import { createNativeWindowCloseController } from './window-close';

/** 原生窗口生命周期显式依赖 */
export interface NativeWindowLifecycleDeps {
  activeBridge: NativeWindowBridge | null;
  isMounted: () => boolean;
  coordinateInFlightCloneBeforeWindowClose: () => Promise<boolean>;
  onBeforeClose: () => void;
  resolveWorkspaceViewportWidth: () => number;
  isCurrentRepoAndLayoutScope: (
    expectedRepoId: string | null,
    expectedEpoch: number,
  ) => boolean;
  isApplyingRestoredBounds: () => boolean;
  scheduleNativeBoundsCommit: () => void;
  onFileDropEvent?: (event: NativeFileDropEvent) => void;
}

/** 挂载原生窗口监听与程序化关闭流程 */
export function attachNativeWindowLifecycle(deps: NativeWindowLifecycleDeps) {
  const { activeBridge, isMounted } = deps;

  const nativeCloseController =
    activeBridge !== null
      ? createNativeWindowCloseController({
          bridge: activeBridge,
          beforeClose: deps.coordinateInFlightCloneBeforeWindowClose,
          onBeforeClose: deps.onBeforeClose,
          prepareAndFlushLayout: async () => {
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
                  commit: false,
                },
              );
            }
            await layoutStore.flush();
          },
        })
      : null;

  const nativeWindowUnlistens: UnlistenFn[] = [];
  const registerNativeUnlisten = (unlisten: UnlistenFn): void => {
    if (!isMounted()) {
      try {
        unlisten();
      } catch {
        // 忽略卸载后的单次解绑异常
      }
      return;
    }
    nativeWindowUnlistens.push(unlisten);
  };

  // P0-02 / P1-08 / 11A P1-06：在 Tauri 原生桌面运行时接入窗口几何读取、resize/move/scale 监听与防提前释放的关闭落盘流程
  if (activeBridge !== null) {
    void activeBridge
      .readGeometry()
      .then((geom) => {
        if (!isMounted() || geom === null) {
          return;
        }
        layoutStore.setViewportWidth(deps.resolveWorkspaceViewportWidth());
      })
      .catch(() => {
        // 非 Tauri 或权限受限时静默降级
      });

    void activeBridge
      .onResized(({ width, height }) => {
        if (!isMounted()) {
          return;
        }
        layoutStore.setViewportWidth(deps.resolveWorkspaceViewportWidth());
        if (
          deps.isApplyingRestoredBounds() ||
          !deps.isCurrentRepoAndLayoutScope(
            repoStore.activeRepoId,
            repoStore.selectionGeneration,
          )
        ) {
          return;
        }
        layoutStore.setWindowBounds({ width, height }, { commit: false });
        deps.scheduleNativeBoundsCommit();
      })
      .then(registerNativeUnlisten)
      .catch(() => {});

    void activeBridge
      .onMoved(({ x, y }) => {
        const expectedRepoId = repoStore.activeRepoId;
        const expectedEpoch = repoStore.selectionGeneration;
        if (
          !isMounted() ||
          deps.isApplyingRestoredBounds() ||
          !deps.isCurrentRepoAndLayoutScope(expectedRepoId, expectedEpoch)
        ) {
          return;
        }
        layoutStore.setWindowBounds({ x, y }, { commit: false });
        void activeBridge
          .readGeometry()
          .then((geom) => {
            if (
              !isMounted() ||
              deps.isApplyingRestoredBounds() ||
              !deps.isCurrentRepoAndLayoutScope(expectedRepoId, expectedEpoch) ||
              geom === null ||
              geom.displayId === layoutStore.layout.displayId
            ) {
              return;
            }
            layoutStore.setWindowBounds({ displayId: geom.displayId }, { commit: false });
          })
          .catch(() => {});
        deps.scheduleNativeBoundsCommit();
      })
      .then(registerNativeUnlisten)
      .catch(() => {});

    void activeBridge
      .onScaleChanged(({ width, height }) => {
        if (!isMounted()) {
          return;
        }
        const expectedRepoId = repoStore.activeRepoId;
        const expectedEpoch = repoStore.selectionGeneration;
        if (
          deps.isApplyingRestoredBounds() ||
          !deps.isCurrentRepoAndLayoutScope(expectedRepoId, expectedEpoch)
        ) {
          return;
        }
        void activeBridge
          .listMonitors()
          .then((monitors) => {
            if (
              !isMounted() ||
              deps.isApplyingRestoredBounds() ||
              !deps.isCurrentRepoAndLayoutScope(expectedRepoId, expectedEpoch)
            ) {
              return;
            }
            // onScaleChanged 收到的 width/height 已由底层按新 DPI 换算为逻辑尺寸，仅做一次可见屏边界钳位，绝不重复缩放
            layoutStore.setWindowBounds(
              { width, height },
              {
                displays: monitors.length > 0 ? monitors : undefined,
                commit: false,
              },
            );
            layoutStore.setViewportWidth(deps.resolveWorkspaceViewportWidth());
            deps.scheduleNativeBoundsCommit();
          })
          .catch(() => {
            if (
              !isMounted() ||
              deps.isApplyingRestoredBounds() ||
              !deps.isCurrentRepoAndLayoutScope(expectedRepoId, expectedEpoch)
            ) {
              return;
            }
            layoutStore.setWindowBounds({ width, height }, { commit: false });
            deps.scheduleNativeBoundsCommit();
          });
      })
      .then(registerNativeUnlisten)
      .catch(() => {});

    void activeBridge
      .onCloseRequested(async (event) => {
        if (nativeCloseController === null) {
          return;
        }
        await nativeCloseController.handleCloseRequested(event);
      })
      .then(registerNativeUnlisten)
      .catch(() => {});

    if (typeof activeBridge.onDragDrop === 'function' && deps.onFileDropEvent !== undefined) {
      const handleFileDrop = deps.onFileDropEvent;
      void activeBridge
        .onDragDrop((event) => {
          if (!isMounted()) {
            return;
          }
          handleFileDrop(event);
        })
        .then(registerNativeUnlisten)
        .catch(() => {});
    }
  }

  const flushAndCloseNativeWindow = async (forceDestroy: boolean): Promise<void> => {
    if (nativeCloseController !== null) {
      await nativeCloseController.requestProgrammaticClose(forceDestroy);
      return;
    }
    const canClose = await deps.coordinateInFlightCloneBeforeWindowClose();
    if (!canClose) {
      return;
    }
    deps.onBeforeClose();
    try {
      await layoutStore.flush();
    } catch {
      // 落盘异常时不阻断关闭流程
    }
  };

  function cleanup(): void {
    nativeCloseController?.reset();
    for (const unlisten of nativeWindowUnlistens) {
      try {
        unlisten();
      } catch {
        // 忽略单次解绑异常
      }
    }
    nativeWindowUnlistens.length = 0;
  }

  return { flushAndCloseNativeWindow, cleanup };
}
