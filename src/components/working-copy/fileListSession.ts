// Working Copy 文件列表会话状态辅助：快照刷新选中保位与滚动锚点追踪、外部编辑器代际隔离及 DOM 行定位
import { normalizeCommandError } from '$lib/ipc';
import type { AllowedActions, CommandError, FileStatusEntry } from '$lib/ipc';
import type {
  FileListKeyAction,
  FileListVisibleDirRow,
  FileListVisibleRow,
  ResolveFileListKeyActionOptions,
  ScrollAnchorSnapshot,
} from './fileListModel';
import {
  captureScrollAnchor,
  resolveFileListKeyAction,
  resolveNextSelectionAfterSnapshot,
  restoreScrollTopAfterSnapshot,
} from './fileListTree';

/** 快照变更处理输入 */
export interface ProcessFileListSnapshotInput {
  repoId: string | null;
  files: readonly FileStatusEntry[];
  getEffectiveSelectedPath: () => string | null;
  getListElement: () => HTMLDivElement | null;
  getVisibleRows: () => readonly FileListVisibleRow[];
  getEstimatedRowHeight: () => number;
}

/** 快照变更处理结果 */
export type ProcessFileListSnapshotResult =
  | { kind: 'initialized' }
  | { kind: 'repo_switched' }
  | {
      kind: 'same_repo_updated';
      selectionChanged: boolean;
      nextSelectedPath: string | null;
      nextSelectedEntry: FileStatusEntry | null;
    };

/** 文件列表快照与滚动锚点追踪器接口 */
export interface FileListSnapshotTracker {
  /** 处理一次 repoId / files 快照更新，自动区分初始化、切仓重置与同仓保位刷新 */
  processUpdate: (
    input: ProcessFileListSnapshotInput,
  ) => ProcessFileListSnapshotResult;
  /** 记录最新已知选中路径（置于快照刷新之后同步，确保下次刷新按最新选中项计算落点） */
  syncKnownSelectedPath: (selectedPath: string | null) => void;
  /** 在列表滚动时捕获当前视口锚点 */
  recordScrollAnchor: (
    rows: readonly FileListVisibleRow[],
    scrollTop: number,
    rowHeight: number,
  ) => void;
}

/** 创建文件列表快照与滚动锚点追踪器 */
export function createFileListSnapshotTracker(): FileListSnapshotTracker {
  let lastProcessedRepoId: string | null | undefined = undefined;
  let lastProcessedFiles: readonly FileStatusEntry[] = [];
  let lastKnownSelectedPath: string | null = null;
  let lastScrollAnchor: ScrollAnchorSnapshot | null = null;

  return {
    processUpdate(input: ProcessFileListSnapshotInput): ProcessFileListSnapshotResult {
      const { repoId: currentRepoId, files: currentFiles } = input;

      if (lastProcessedRepoId === undefined) {
        lastProcessedRepoId = currentRepoId;
        lastProcessedFiles = [...currentFiles];
        lastKnownSelectedPath = input.getEffectiveSelectedPath();
        return { kind: 'initialized' };
      }

      if (currentRepoId !== lastProcessedRepoId) {
        lastProcessedRepoId = currentRepoId;
        lastProcessedFiles = [...currentFiles];
        lastKnownSelectedPath = null;
        lastScrollAnchor = null;
        const currentList = input.getListElement();
        if (currentList) {
          currentList.scrollTop = 0;
        }
        return { kind: 'repo_switched' };
      }

      const prevFiles = lastProcessedFiles;
      lastProcessedFiles = [...currentFiles];

      const prevSel = lastKnownSelectedPath;
      const nextSel = resolveNextSelectionAfterSnapshot(prevFiles, currentFiles, prevSel);
      lastKnownSelectedPath = nextSel;

      const selectionChanged = nextSel !== prevSel;
      const nextSelectedEntry =
        selectionChanged && nextSel !== null
          ? currentFiles.find((file) => file.repoPath === nextSel) ?? null
          : null;

      const currentList = input.getListElement();
      const savedAnchor = lastScrollAnchor;
      if (currentList && savedAnchor !== null) {
        const currentRows = input.getVisibleRows();
        const rowHeight = input.getEstimatedRowHeight();
        const restoredTop = restoreScrollTopAfterSnapshot(
          currentRows,
          savedAnchor,
          rowHeight,
          currentList.clientHeight > 0 ? currentList.clientHeight : undefined,
        );
        currentList.scrollTop = restoredTop;
        lastScrollAnchor = captureScrollAnchor(currentRows, restoredTop, rowHeight);
      }

      return {
        kind: 'same_repo_updated',
        selectionChanged,
        nextSelectedPath: nextSel,
        nextSelectedEntry,
      };
    },

    syncKnownSelectedPath(selectedPath: string | null): void {
      lastKnownSelectedPath = selectedPath;
    },

    recordScrollAnchor(
      rows: readonly FileListVisibleRow[],
      scrollTop: number,
      rowHeight: number,
    ): void {
      lastScrollAnchor = captureScrollAnchor(rows, scrollTop, rowHeight);
    },
  };
}

/** 外部冲突编辑器打开状态快照（含防重入加载路径、最近错误与可重试目标路径） */
export interface ConflictEditorLaunchState {
  pendingPath: string | null;
  error: CommandError | null;
  lastFailedPath: string | null;
}

/** 外部冲突编辑器单次触发结果 */
export interface ConflictEditorLaunchResult {
  ok: boolean;
  skipped: boolean;
  stale: boolean;
  error: CommandError | null;
}

/** 外部冲突编辑器打开器（按代际与令牌隔离跨仓/迟到异常，提供加载态防重入与失败重试支持） */
export interface ConflictEditorLauncher {
  /** 读取当前外部编辑器打开状态快照 */
  getState: () => ConflictEditorLaunchState;
  /** 切仓时递增代际并清空残留加载态、失败路径与错误 */
  reset: () => void;
  /** 手动关闭当前编辑器错误并清理重试目标 */
  clearError: () => void;
  /** 触发外部编辑器打开冲突文件（在途期间严格防重入） */
  open: (
    repoPath: string,
    options: {
      repoId: string | null;
      hasActiveRepo: boolean;
      isBusy: boolean;
      handler: ((repoPath: string) => void | Promise<void>) | undefined;
      getCurrentRepoId: () => string | null;
    },
  ) => Promise<ConflictEditorLaunchResult>;
}

/** 创建带跨仓代际隔离与加载防重入的冲突外部编辑器调度器 */
export function createConflictEditorLauncher(
  onStateChange: (state: ConflictEditorLaunchState) => void,
): ConflictEditorLauncher {
  let generation = 1;
  let requestToken = 0;
  let state: ConflictEditorLaunchState = {
    pendingPath: null,
    error: null,
    lastFailedPath: null,
  };

  const emit = (next: ConflictEditorLaunchState): void => {
    state = next;
    onStateChange({ ...state });
  };

  return {
    getState(): ConflictEditorLaunchState {
      return { ...state };
    },

    reset(): void {
      generation += 1;
      emit({
        pendingPath: null,
        error: null,
        lastFailedPath: null,
      });
    },

    clearError(): void {
      emit({
        ...state,
        error: null,
        lastFailedPath: null,
      });
    },

    async open(repoPath, options): Promise<ConflictEditorLaunchResult> {
      const { repoId, hasActiveRepo, isBusy, handler, getCurrentRepoId } = options;
      if (!hasActiveRepo || isBusy || !handler || state.pendingPath !== null) {
        return {
          ok: false,
          skipped: true,
          stale: false,
          error: null,
        };
      }
      const reqGen = generation;
      const reqRepoId = repoId;
      const reqToken = ++requestToken;
      emit({
        pendingPath: repoPath,
        error: null,
        lastFailedPath: null,
      });
      try {
        await handler(repoPath);
        if (
          reqGen !== generation ||
          reqRepoId !== getCurrentRepoId() ||
          reqToken !== requestToken
        ) {
          return {
            ok: false,
            skipped: false,
            stale: true,
            error: null,
          };
        }
        emit({
          pendingPath: null,
          error: null,
          lastFailedPath: null,
        });
        return {
          ok: true,
          skipped: false,
          stale: false,
          error: null,
        };
      } catch (err: unknown) {
        const normalized = normalizeCommandError(err);
        if (
          reqGen !== generation ||
          reqRepoId !== getCurrentRepoId() ||
          reqToken !== requestToken
        ) {
          return {
            ok: false,
            skipped: false,
            stale: true,
            error: normalized,
          };
        }
        emit({
          pendingPath: null,
          error: normalized,
          lastFailedPath: repoPath,
        });
        return {
          ok: false,
          skipped: false,
          stale: false,
          error: normalized,
        };
      }
    },
  };
}

/** 按 data-row-id 在文件列表视口中安全查找可聚焦的 DOM 行元素 */
export function queryFileListRowElement(
  listElement: HTMLDivElement | null,
  rowId: string,
): HTMLElement | null {
  if (!listElement) {
    return null;
  }
  const escaped = rowId.replace(/\\/g, '\\\\').replace(/"/g, '\\"');
  const candidate = listElement.querySelector(`[data-row-id="${escaped}"]`);
  return candidate instanceof HTMLElement ? candidate : null;
}

/** 解析列表容器键盘事件的当前有效行 ID（聚焦行优先，其次选中文件行） */
export function resolveContainerFocusedRowId(
  visibleRows: readonly FileListVisibleRow[],
  focusedRowId: string | null,
  effectiveSelectedPath: string | null,
): string | null {
  if (focusedRowId !== null && visibleRows.some((row) => row.id === focusedRowId)) {
    return focusedRowId;
  }
  if (
    effectiveSelectedPath !== null &&
    visibleRows.some((row) => row.id === `file:${effectiveSelectedPath}`)
  ) {
    return `file:${effectiveSelectedPath}`;
  }
  return null;
}

/** 列表键盘事件分发上下文 */
export interface FileListKeyboardContext {
  getFiles: () => readonly FileStatusEntry[];
  getVisibleRows: () => readonly FileListVisibleRow[];
  getFocusedRowId: () => string | null;
  getEffectiveSelectedPath: () => string | null;
  isUncontrolledSelection: () => boolean;
  hasActiveRepo: () => boolean;
  getAllowedActions: () => AllowedActions | undefined;
  isKeyboardBusy: () => boolean;
  isPathInFlight: (repoPath: string) => boolean;
  hasStageHandler: () => boolean;
  hasUnstageHandler: () => boolean;
  focusRowElement: (rowId: string) => void;
  setLocalSelectedPath: (repoPath: string | null) => void;
  notifySelectFile: (entry: FileStatusEntry | null) => void;
  triggerToggleFile: (entry: FileStatusEntry, requireSelected: boolean) => void;
  triggerToggleDirectory?: (row: FileListVisibleDirRow) => void;
  setDirCollapsed: (dirPath: string, collapsed: boolean) => void;
  toggleDirCollapsed: (dirPath: string) => void;
}

/** 创建文件列表键盘导航与 Space 切换暂存分发器（统一行级与容器级快捷键语义） */
export function createFileListKeyboardDispatcher(ctx: FileListKeyboardContext): {
  handleRowKeyDown: (event: KeyboardEvent, row: FileListVisibleRow) => void;
  handleListContainerKeyDown: (event: KeyboardEvent) => void;
} {
  function buildOptions(): ResolveFileListKeyActionOptions {
    return {
      selectedPath: ctx.getEffectiveSelectedPath(),
      hasRepo: ctx.hasActiveRepo(),
      allowedActions: ctx.getAllowedActions(),
      isBusy: ctx.isKeyboardBusy(),
      isPending: (targetPath) => ctx.isPathInFlight(targetPath),
      hasStageHandler: ctx.hasStageHandler(),
      hasUnstageHandler: ctx.hasUnstageHandler(),
    };
  }

  function applyAction(action: FileListKeyAction): void {
    switch (action.type) {
      case 'select': {
        ctx.focusRowElement(action.rowId);
        if (action.repoPath !== null) {
          if (ctx.isUncontrolledSelection()) {
            ctx.setLocalSelectedPath(action.repoPath);
          }
          const matched =
            ctx.getFiles().find((file) => file.repoPath === action.repoPath) ?? null;
          ctx.notifySelectFile(matched);
        }
        break;
      }
      case 'toggle_stage': {
        ctx.triggerToggleFile(action.entry, true);
        break;
      }
      case 'toggle_dir_stage': {
        ctx.triggerToggleDirectory?.(action.row);
        break;
      }
      case 'expand_dir': {
        ctx.setDirCollapsed(action.dirPath, false);
        break;
      }
      case 'collapse_dir': {
        ctx.setDirCollapsed(action.dirPath, true);
        break;
      }
      case 'toggle_dir': {
        ctx.toggleDirCollapsed(action.dirPath);
        break;
      }
      case 'none':
        break;
    }
  }

  return {
    handleRowKeyDown(event: KeyboardEvent, row: FileListVisibleRow): void {
      const action = resolveFileListKeyAction(
        ctx.getVisibleRows(),
        row.id,
        event,
        buildOptions(),
      );
      if (action.type === 'none') {
        return;
      }
      event.preventDefault();
      event.stopPropagation();
      applyAction(action);
    },

    handleListContainerKeyDown(event: KeyboardEvent): void {
      if (event.target !== event.currentTarget) {
        return;
      }
      const rows = ctx.getVisibleRows();
      const explicitRowId = resolveContainerFocusedRowId(
        rows,
        ctx.getFocusedRowId(),
        ctx.getEffectiveSelectedPath(),
      );
      const action = resolveFileListKeyAction(
        rows,
        explicitRowId,
        event,
        buildOptions(),
      );
      if (action.type === 'none') {
        return;
      }
      event.preventDefault();
      applyAction(action);
    },
  };
}
