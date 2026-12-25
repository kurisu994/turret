// Open Quickly 会话代次控制器与窗口打开态聚合模块（负责 R1-P2-02 跨代次防污染与 R1-P2-03 权威快照刷新）
import {
  getIpcTransportAdapter,
  isTauriRuntime,
  normalizeCommandError,
} from '$lib/ipc';
import {
  bookmarksList,
  windowFocusOrOpenRepo,
  type BookmarkStoreSnapshot,
  type WindowFocusRequest,
  type WindowFocusResponse,
} from '$lib/ipc_m11';
import { executeOpenQuicklyCandidate } from './OpenQuickly.candidates';
import { sanitizeOpenQuicklyError } from './OpenQuickly.search';
import type {
  OpenQuicklyCandidate,
  OpenQuicklyOpenResult,
} from './OpenQuickly.types';

/** 合并后的窗口打开态结构（供 buildOpenQuicklyCandidates 判定「已打开 · 聚焦窗口」） */
export interface MergedOpenQuicklyWindowState {
  openRepoIds: ReadonlySet<string>;
  openRepoPaths: ReadonlySet<string>;
  openWindowsByRepoId: Readonly<Record<string, string>>;
}

/**
 * 合并外部权威窗口映射与独立模式运行期缓存：
 * 当父壳传入外部窗口映射任一属性时以其为权威来源，避免关闭窗口后被旧运行期缓存反向污染（R1-P2-03）。
 */
export function mergeOpenQuicklyWindowState(input: {
  activeRepoId: string | null;
  activeWorktreePath: string | null;
  openRepoIds?: readonly string[] | ReadonlySet<string>;
  openRepoPaths?: readonly string[] | ReadonlySet<string>;
  openWindowsByRepoId?: Readonly<Record<string, string>>;
  runtimeOpenRepoIds: readonly string[];
  runtimeOpenPaths: readonly string[];
  runtimeWindowsByRepoId: Readonly<Record<string, string>>;
}): MergedOpenQuicklyWindowState {
  const hasExternalAuthority =
    input.openRepoIds !== undefined ||
    input.openRepoPaths !== undefined ||
    input.openWindowsByRepoId !== undefined;

  const mergedIds = new Set<string>(
    hasExternalAuthority ? [] : input.runtimeOpenRepoIds,
  );
  if (input.activeRepoId && input.activeRepoId.trim().length > 0) {
    mergedIds.add(input.activeRepoId.trim());
  }
  if (input.openRepoIds) {
    for (const id of input.openRepoIds) {
      if (id.trim().length > 0) {
        mergedIds.add(id.trim());
      }
    }
  }
  if (input.openWindowsByRepoId) {
    for (const [id, label] of Object.entries(input.openWindowsByRepoId)) {
      if (id.trim().length > 0 && label.trim().length > 0) {
        mergedIds.add(id.trim());
      }
    }
  }

  const mergedPaths = new Set<string>(
    hasExternalAuthority ? [] : input.runtimeOpenPaths,
  );
  if (input.activeWorktreePath && input.activeWorktreePath.trim().length > 0) {
    mergedPaths.add(input.activeWorktreePath);
  }
  if (input.openRepoPaths) {
    for (const p of input.openRepoPaths) {
      if (p.trim().length > 0) {
        mergedPaths.add(p);
      }
    }
  }

  const mergedWindows: Record<string, string> = hasExternalAuthority
    ? { ...(input.openWindowsByRepoId ?? {}) }
    : { ...input.runtimeWindowsByRepoId };

  return {
    openRepoIds: mergedIds,
    openRepoPaths: mergedPaths,
    openWindowsByRepoId: mergedWindows,
  };
}

/** Open Quickly 会话控制器运行期状态快照 */
export interface OpenQuicklySessionState {
  loadingList: boolean;
  submitting: boolean;
  errorMessage: string | null;
  loadedSnapshot: BookmarkStoreSnapshot | null;
  preferLoadedSnapshot: boolean;
  runtimeOpenRepoIds: readonly string[];
  runtimeOpenPaths: readonly string[];
  runtimeWindowsByRepoId: Readonly<Record<string, string>>;
}

/** 创建 Open Quickly 会话控制器所需外部依赖读取器 */
export interface OpenQuicklySessionDeps {
  isOpen: () => boolean;
  getAutoLoadOnOpen: () => boolean;
  hasControlledLists: () => boolean;
  getExternalSnapshot: () => BookmarkStoreSnapshot | null | undefined;
  getListBookmarks: () => (() => Promise<BookmarkStoreSnapshot>) | undefined;
  getFocusOrOpenRepo: () =>
    | ((request: WindowFocusRequest) => Promise<WindowFocusResponse>)
    | undefined;
  getPreferredWindowLabel: () => string | null;
  onSnapshotChange: (snapshot: BookmarkStoreSnapshot) => void;
  onOpenRepo: (result: OpenQuicklyOpenResult) => void;
  onCandidateCommitted: () => void;
}

/** Open Quickly 会话控制器接口 */
export interface OpenQuicklySessionController {
  getState(): OpenQuicklySessionState;
  subscribe(listener: (state: OpenQuicklySessionState) => void): () => void;
  markActive(): void;
  invalidateActiveSession(): void;
  beginOpenSession(): void;
  recordExternalSnapshotUpdated(): void;
  clearError(): void;
  openCandidate(candidate: OpenQuicklyCandidate): Promise<void>;
  dispose(): void;
}

/**
 * 创建 Open Quickly 会话代次控制器：
 * - 每次打开推进 openGeneration 与 submitGeneration，隔离关闭重开后的旧代次成功/失败响应（R1-P2-02）；
 * - 每次激活按需拉取权威书签与最近仓库快照，并仅在确认打开/聚焦时记录运行期窗口（排除 ReservedConcurrent，R1-P2-03）。
 */
export function createOpenQuicklySessionController(
  deps: OpenQuicklySessionDeps,
): OpenQuicklySessionController {
  let loadingList = false;
  let submitting = false;
  let errorMessage: string | null = null;
  let loadedSnapshot: BookmarkStoreSnapshot | null = null;
  let preferLoadedSnapshot = false;
  let runtimeOpenRepoIds: string[] = [];
  let runtimeOpenPaths: string[] = [];
  let runtimeWindowsByRepoId: Record<string, string> = {};

  let openGeneration = 0;
  let submitGeneration = 0;
  let loadSeq = 0;
  let disposed = false;
  const listeners = new Set<(state: OpenQuicklySessionState) => void>();

  function getState(): OpenQuicklySessionState {
    return {
      loadingList,
      submitting,
      errorMessage,
      loadedSnapshot,
      preferLoadedSnapshot,
      runtimeOpenRepoIds,
      runtimeOpenPaths,
      runtimeWindowsByRepoId,
    };
  }

  function emit(): void {
    if (disposed) {
      return;
    }
    const current = getState();
    for (const listener of listeners) {
      listener(current);
    }
  }

  function subscribe(
    listener: (state: OpenQuicklySessionState) => void,
  ): () => void {
    listeners.add(listener);
    return () => {
      listeners.delete(listener);
    };
  }

  /** 作废当前面板代次的在途加载与提交请求，杜绝旧响应关闭或污染新打开的面板（R1-P2-02） */
  function invalidateActiveSession(): void {
    openGeneration += 1;
    submitGeneration += 1;
    loadSeq += 1;
    loadingList = false;
    submitting = false;
    errorMessage = null;
    emit();
  }

  /** 每次面板打开激活时主动拉取权威书签与最近记录快照（即使外部已传初始 snapshot 也不跳过刷新，R1-P2-03） */
  async function loadBookmarksForOpen(capturedOpenGen: number): Promise<void> {
    if (!deps.getAutoLoadOnOpen() || deps.hasControlledLists()) {
      return;
    }
    const listBookmarksFn = deps.getListBookmarks();
    const hasIpcSource =
      listBookmarksFn !== undefined ||
      isTauriRuntime() ||
      getIpcTransportAdapter() !== null;
    const extSnapshot = deps.getExternalSnapshot();
    if (!hasIpcSource && extSnapshot !== undefined && extSnapshot !== null) {
      return;
    }
    const mySeq = ++loadSeq;
    loadingList = true;
    emit();
    try {
      const fresh = await (listBookmarksFn ?? bookmarksList)();
      if (
        disposed ||
        !deps.isOpen() ||
        capturedOpenGen !== openGeneration ||
        mySeq !== loadSeq
      ) {
        return;
      }
      loadedSnapshot = fresh;
      preferLoadedSnapshot = true;
      emit();
      deps.onSnapshotChange(fresh);
    } catch (err) {
      if (
        disposed ||
        !deps.isOpen() ||
        capturedOpenGen !== openGeneration ||
        mySeq !== loadSeq
      ) {
        return;
      }
      const normalized = sanitizeOpenQuicklyError(normalizeCommandError(err));
      errorMessage = `[${normalized.code}] ${normalized.message}`;
      emit();
    } finally {
      if (
        !disposed &&
        capturedOpenGen === openGeneration &&
        mySeq === loadSeq
      ) {
        loadingList = false;
        emit();
      }
    }
  }

  function beginOpenSession(): void {
    openGeneration += 1;
    submitGeneration += 1;
    const currentOpenGen = openGeneration;
    submitting = false;
    errorMessage = null;
    emit();
    void loadBookmarksForOpen(currentOpenGen);
  }

  function recordExternalSnapshotUpdated(): void {
    if (!preferLoadedSnapshot) {
      return;
    }
    preferLoadedSnapshot = false;
    emit();
  }

  function clearError(): void {
    if (errorMessage === null) {
      return;
    }
    errorMessage = null;
    emit();
  }

  async function openCandidate(candidate: OpenQuicklyCandidate): Promise<void> {
    if (disposed || !deps.isOpen() || submitting) {
      return;
    }
    const capturedOpenGen = openGeneration;
    const capturedSubmitGen = ++submitGeneration;
    submitting = true;
    errorMessage = null;
    emit();

    let result: OpenQuicklyOpenResult;
    try {
      result = await executeOpenQuicklyCandidate(candidate, {
        focusOrOpenRepo: deps.getFocusOrOpenRepo() ?? windowFocusOrOpenRepo,
        preferredWindowLabel: deps.getPreferredWindowLabel(),
      });
    } catch (err) {
      if (
        disposed ||
        !deps.isOpen() ||
        capturedOpenGen !== openGeneration ||
        capturedSubmitGen !== submitGeneration
      ) {
        return;
      }
      submitting = false;
      const normalized = sanitizeOpenQuicklyError(normalizeCommandError(err));
      errorMessage = `[${normalized.code}] ${normalized.message}`;
      emit();
      return;
    }

    // 旧打开代次或旧提交代次的成功/失败响应严禁关闭或污染当前新面板（R1-P2-02）
    if (
      disposed ||
      !deps.isOpen() ||
      capturedOpenGen !== openGeneration ||
      capturedSubmitGen !== submitGeneration
    ) {
      return;
    }

    submitting = false;

    if (!result.ok || result.response === null) {
      if (result.error) {
        errorMessage = `[${result.error.code}] ${result.error.message}`;
      }
      emit();
      return;
    }

    const resp = result.response;
    // 仅确认已打开或聚焦既有窗口时记录独立模式运行期窗口映射，严格排除 ReservedConcurrent（R1-P2-03）
    if (result.openedNewWindow || result.focusedExistingWindow) {
      if (resp.repoId.trim().length > 0) {
        if (!runtimeOpenRepoIds.includes(resp.repoId)) {
          runtimeOpenRepoIds = [...runtimeOpenRepoIds, resp.repoId];
        }
        if (resp.windowLabel.trim().length > 0) {
          runtimeWindowsByRepoId = {
            ...runtimeWindowsByRepoId,
            [resp.repoId]: resp.windowLabel,
          };
        }
      }
      if (
        resp.canonicalWorktreePath.trim().length > 0 &&
        !runtimeOpenPaths.includes(resp.canonicalWorktreePath)
      ) {
        runtimeOpenPaths = [...runtimeOpenPaths, resp.canonicalWorktreePath];
      }
    }

    emit();
    deps.onOpenRepo(result);

    // 若回调期间面板已关闭或切换到新打开代次，绝不误关新面板
    if (
      disposed ||
      !deps.isOpen() ||
      capturedOpenGen !== openGeneration ||
      capturedSubmitGen !== submitGeneration
    ) {
      return;
    }

    deps.onCandidateCommitted();
  }

  function markActive(): void {
    disposed = false;
  }

  function dispose(): void {
    disposed = true;
    openGeneration += 1;
    submitGeneration += 1;
    loadSeq += 1;
    loadingList = false;
    submitting = false;
    errorMessage = null;
    listeners.clear();
  }

  return {
    getState,
    subscribe,
    markActive,
    invalidateActiveSession,
    beginOpenSession,
    recordExternalSnapshotUpdated,
    clearError,
    openCandidate,
    dispose,
  };
}
