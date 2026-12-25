// 提交详情控制器与内置 DiffViewer 之间的只读桥接控制器工厂（纯 TS，不依赖组件）
import { untrack } from 'svelte';
import type { HighlightedToken, ShikiThemeMode } from '../diff-viewer/shiki.worker';
import type {
  CommitDetailsController,
  DiffViewMode,
  DiffViewerController,
  DiffViewerState,
} from './commit-details-types';

/** 为提交详情控制器创建供内置 DiffViewer 消费的轻量桥接控制器 */
export function createCommitDetailsDiffViewerBridge(params: {
  controller: CommitDetailsController;
  getActiveViewMode: () => DiffViewMode;
  getTheme: () => ShikiThemeMode;
  emptyHighlightedLines: ReadonlyMap<string, readonly HighlightedToken[]>;
}): DiffViewerController {
  const ctrl = params.controller;

  function buildBridgeState(): DiffViewerState {
    const state = ctrl.getState();
    return {
      target:
        state.repoId !== null && state.selectedFilePath !== null
          ? {
              repoId: state.repoId,
              repoPath: state.selectedFilePath,
              stateVersion: state.stateVersion,
              indexVersion: state.indexVersion,
            }
          : null,
      basis: 'Commit',
      ignoreWhitespace: state.ignoreWhitespace,
      viewMode: untrack(() => params.getActiveViewMode()),
      theme: untrack(() => params.getTheme()),
      activeDiff: state.activeDiff,
      loading: false,
      error: null,
      activeRequestId: state.activeDiffRequestId,
      selectionGeneration: state.generation,
      droppedStaleCount: state.droppedStaleDiffCount,
      lastDroppedReason: null,
      expandedChunks: state.expandedChunks,
      expandingChunkKeys: state.expandingChunkKeys,
      chunkErrors: state.chunkErrors,
      highlightedLines: params.emptyHighlightedLines,
      highlightLanguage: '',
      highlightPending: false,
      releasedPreviewHandles: state.releasedPreviewHandles,
    };
  }

  return {
    getState: buildBridgeState,
    subscribe: (listener) =>
      ctrl.subscribe(() => {
        listener(buildBridgeState());
      }),
    setTarget: () => Promise.resolve(ctrl.getState().activeDiff),
    setBasis: () => Promise.resolve(ctrl.getState().activeDiff),
    setIgnoreWhitespace: () => Promise.resolve(ctrl.getState().activeDiff),
    setViewMode: () => {
      // 视图模式由 CommitDetails 受控透传管理
    },
    setTheme: () => Promise.resolve(),
    loadDiff: () => ctrl.reloadDiff(),
    expandChunk: (slice) => ctrl.expandChunk(slice),
    applyExternalResponse: () => ({ valid: false, reason: 'missing_target' }),
    markPreviewHandlesHandedOff: () => {
      // 句柄释放去重由 CommitDetailsController 与 coordinatedReleasePreview 统一托管
    },
    releasePreviewHandle: (previewHandle, ctx) =>
      ctrl.releasePreviewHandle(previewHandle, ctx),
    waitForHighlight: () => Promise.resolve(),
    dispose: () => {
      // 控制器生命周期由 CommitDetails 托管，不由子 DiffViewer 销毁
    },
  };
}
