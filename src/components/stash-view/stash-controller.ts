// Stash 列表与详情异步竞态控制器（12B.4）：
// - 严格绑定 repoId 与 selectionGeneration（会话令牌），切仓/关仓或代次变更时立即清空旧数据并作废在途请求；
// - 列表与详情分别维护单调递增 requestId/序号，任何过期响应一律丢弃且计数可观测；
// - 支持 Worktree / IndexOnly 预览来源切换，防止旧源预览回写覆盖新源。
import {
  normalizeCommandError,
  repoGetStashDetail,
  repoListStashes,
  type StashDetailRequest,
  type StashDetailResponse,
  type StashFileSource,
  type StashListRequest,
  type StashListResponse,
} from '$lib/ipc';
import { redactCommandError } from '../toolbar/Activity.redact';
import { resolveStashFileSource } from './stash-model';
import type {
  StashViewController,
  StashViewControllerOptions,
  StashViewState,
} from './stash-types';

const defaultListFetcher = (
  request: StashListRequest,
): Promise<StashListResponse> => repoListStashes(request);

const defaultDetailFetcher = (
  request: StashDetailRequest,
): Promise<StashDetailResponse> => repoGetStashDetail(request);

/** 创建 Stash 视图异步状态与竞态隔离控制器 */
export function createStashViewController(
  options: StashViewControllerOptions = {},
): StashViewController {
  const listFetcher = options.listFetcher ?? defaultListFetcher;
  const detailFetcher = options.detailFetcher ?? defaultDetailFetcher;
  const listeners = new Set<(state: StashViewState) => void>();
  if (options.onChange !== undefined) {
    listeners.add(options.onChange);
  }

  let disposed = false;
  let listReqSeq = 0;
  let detailReqSeq = 0;

  let state: StashViewState = {
    repoId: null,
    selectionGeneration: 0,
    sessionToken: 1,
    entries: [],
    stateVersion: null,
    loadingList: false,
    listError: null,
    selectedStashOid: null,
    detail: null,
    loadingDetail: false,
    detailError: null,
    selectedPreviewPath: null,
    selectedPreviewSource: null,
    activeListRequestId: null,
    activeDetailRequestId: null,
    droppedStaleListCount: 0,
    droppedStaleDetailCount: 0,
  };

  function emit(next: StashViewState): void {
    state = next;
    for (const listener of listeners) {
      listener(state);
    }
  }

  function isSessionCurrent(
    expectedRepoId: string,
    expectedSessionToken: number,
  ): boolean {
    return (
      !disposed &&
      state.repoId === expectedRepoId &&
      state.sessionToken === expectedSessionToken
    );
  }

  /** 拉取指定 Stash 详情与单文件预览，按递增 detailReqSeq 与会话令牌过滤过期响应 */
  async function loadDetailInternal(params: {
    readonly stashOid: string;
    readonly previewPath: string | null;
    readonly previewSource: StashFileSource | null;
  }): Promise<StashDetailResponse | null> {
    if (disposed || state.repoId === null) {
      return null;
    }
    const targetRepoId = state.repoId;
    const capturedSession = state.sessionToken;
    detailReqSeq += 1;
    const requestId = `stash-detail-${capturedSession}-${detailReqSeq}`;
    const isSameLoadedStash =
      state.detail !== null &&
      state.detail.repoId === targetRepoId &&
      state.detail.entry.stashOid.toLowerCase() === params.stashOid.toLowerCase();

    // W3B-R1-P1-01：切换到不同 Stash 条目时立即清空旧条目详情，杜绝加载期间或失败后残留上一条 Stash 身份
    emit({
      ...state,
      selectedStashOid: params.stashOid,
      detail: isSameLoadedStash ? state.detail : null,
      selectedPreviewPath: params.previewPath,
      selectedPreviewSource: params.previewSource,
      loadingDetail: true,
      detailError: null,
      activeDetailRequestId: requestId,
    });

    const request: StashDetailRequest = {
      repoId: targetRepoId,
      expectedStashOid: params.stashOid,
      ...(params.previewPath !== null ? { previewPath: params.previewPath } : {}),
      ...(params.previewPath !== null && params.previewSource !== null
        ? { previewSource: params.previewSource }
        : {}),
    };

    try {
      const response = await detailFetcher(request);
      const isValid =
        isSessionCurrent(targetRepoId, capturedSession) &&
        state.activeDetailRequestId === requestId &&
        response.repoId === targetRepoId &&
        response.entry.stashOid.toLowerCase() === params.stashOid.toLowerCase();

      if (!isValid) {
        if (!disposed) {
          emit({
            ...state,
            droppedStaleDetailCount: state.droppedStaleDetailCount + 1,
          });
        }
        return null;
      }

      const resolvedPath =
        response.preview?.repoPath ??
        params.previewPath ??
        response.files[0]?.repoPath ??
        null;
      const resolvedSource: StashFileSource | null =
        response.preview?.source ??
        (response.preview?.isUntracked
          ? 'Untracked'
          : response.preview?.isIndexOnly
            ? 'IndexOnly'
            : params.previewSource ??
              (response.files[0] !== undefined
                ? resolveStashFileSource(response.files[0])
                : null));

      emit({
        ...state,
        detail: response,
        loadingDetail: false,
        detailError: null,
        selectedPreviewPath: resolvedPath,
        selectedPreviewSource: resolvedSource,
        activeDetailRequestId: null,
      });
      return response;
    } catch (err) {
      if (
        !isSessionCurrent(targetRepoId, capturedSession) ||
        state.activeDetailRequestId !== requestId
      ) {
        if (!disposed) {
          emit({
            ...state,
            droppedStaleDetailCount: state.droppedStaleDetailCount + 1,
          });
        }
        return null;
      }
      const normalized = redactCommandError(normalizeCommandError(err));
      const detailStillMatchesSelected =
        state.detail !== null &&
        state.detail.repoId === targetRepoId &&
        state.detail.entry.stashOid.toLowerCase() ===
          params.stashOid.toLowerCase();
      emit({
        ...state,
        detail: detailStillMatchesSelected ? state.detail : null,
        loadingDetail: false,
        detailError: normalized,
        activeDetailRequestId: null,
      });
      return null;
    }
  }

  /** 拉取当前仓库 Stash 列表，自动保留有效选中或回退首条 */
  async function refreshList(): Promise<StashListResponse | null> {
    if (disposed || state.repoId === null) {
      return null;
    }
    const targetRepoId = state.repoId;
    const capturedSession = state.sessionToken;
    listReqSeq += 1;
    const requestId = `stash-list-${capturedSession}-${listReqSeq}`;

    emit({
      ...state,
      loadingList: true,
      listError: null,
      activeListRequestId: requestId,
    });

    try {
      const response = await listFetcher({ repoId: targetRepoId });
      const isValid =
        isSessionCurrent(targetRepoId, capturedSession) &&
        state.activeListRequestId === requestId &&
        response.repoId === targetRepoId;

      if (!isValid) {
        if (!disposed) {
          emit({
            ...state,
            droppedStaleListCount: state.droppedStaleListCount + 1,
          });
        }
        return null;
      }

      const prevSelected = state.selectedStashOid;
      const stillExists =
        prevSelected !== null &&
        response.stashes.some(
          (item) => item.stashOid.toLowerCase() === prevSelected.toLowerCase(),
        );
      const nextSelectedOid = stillExists
        ? prevSelected
        : (response.stashes[0]?.stashOid ?? null);

      const keepPreviewContext = stillExists;
      const nextPreviewPath = keepPreviewContext ? state.selectedPreviewPath : null;
      const nextPreviewSource = keepPreviewContext
        ? state.selectedPreviewSource
        : null;
      const detailMatchesNextSelected =
        nextSelectedOid !== null &&
        state.detail !== null &&
        state.detail.repoId === targetRepoId &&
        state.detail.entry.stashOid.toLowerCase() ===
          nextSelectedOid.toLowerCase();

      // W3B-R1-P1-01：列表变空或选中条目切换时，同步递增 detailReqSeq 并清空旧详情与在途详情请求 ID，防迟到详情回写
      if (nextSelectedOid === null || !detailMatchesNextSelected) {
        detailReqSeq += 1;
      }

      emit({
        ...state,
        entries: response.stashes,
        stateVersion: response.stateVersion,
        loadingList: false,
        listError: null,
        selectedStashOid: nextSelectedOid,
        detail: detailMatchesNextSelected ? state.detail : null,
        loadingDetail: nextSelectedOid === null ? false : state.loadingDetail,
        detailError:
          nextSelectedOid === null || !detailMatchesNextSelected
            ? null
            : state.detailError,
        selectedPreviewPath: nextPreviewPath,
        selectedPreviewSource: nextPreviewSource,
        activeListRequestId: null,
        activeDetailRequestId:
          nextSelectedOid === null || !detailMatchesNextSelected
            ? null
            : state.activeDetailRequestId,
      });

      if (nextSelectedOid !== null) {
        await loadDetailInternal({
          stashOid: nextSelectedOid,
          previewPath: nextPreviewPath,
          previewSource: nextPreviewSource,
        });
      }
      return response;
    } catch (err) {
      if (
        !isSessionCurrent(targetRepoId, capturedSession) ||
        state.activeListRequestId !== requestId
      ) {
        if (!disposed) {
          emit({
            ...state,
            droppedStaleListCount: state.droppedStaleListCount + 1,
          });
        }
        return null;
      }
      const normalized = redactCommandError(normalizeCommandError(err));
      emit({
        ...state,
        loadingList: false,
        listError: normalized,
        activeListRequestId: null,
      });
      return null;
    }
  }

  /** 绑定当前仓库与会话代次；切仓、关仓或代次变更时立即递增会话令牌并清空旧数据 */
  async function setContext(
    repoId: string | null,
    selectionGeneration = 0,
    opts?: { autoLoad?: boolean },
  ): Promise<StashListResponse | null> {
    if (disposed) {
      return null;
    }
    const normalizedRepoId =
      typeof repoId === 'string' && repoId.trim().length > 0
        ? repoId.trim()
        : null;
    const contextChanged =
      state.repoId !== normalizedRepoId ||
      state.selectionGeneration !== selectionGeneration;

    if (contextChanged) {
      const nextSessionToken = state.sessionToken + 1;
      emit({
        ...state,
        repoId: normalizedRepoId,
        selectionGeneration,
        sessionToken: nextSessionToken,
        entries: [],
        stateVersion: null,
        loadingList: false,
        listError: null,
        selectedStashOid: null,
        detail: null,
        loadingDetail: false,
        detailError: null,
        selectedPreviewPath: null,
        selectedPreviewSource: null,
        activeListRequestId: null,
        activeDetailRequestId: null,
      });
    }

    if (normalizedRepoId === null || opts?.autoLoad === false) {
      return null;
    }
    return await refreshList();
  }

  /** 选中指定 Stash 并加载详情 */
  async function selectStash(
    stashOid: string | null,
    opts?: {
      previewPath?: string | null;
      previewSource?: StashFileSource | null;
    },
  ): Promise<StashDetailResponse | null> {
    if (disposed) {
      return null;
    }
    if (stashOid === null || stashOid.trim().length === 0) {
      detailReqSeq += 1;
      emit({
        ...state,
        selectedStashOid: null,
        detail: null,
        loadingDetail: false,
        detailError: null,
        selectedPreviewPath: null,
        selectedPreviewSource: null,
        activeDetailRequestId: null,
      });
      return null;
    }
    return await loadDetailInternal({
      stashOid: stashOid.trim(),
      previewPath: opts?.previewPath ?? null,
      previewSource: opts?.previewSource ?? null,
    });
  }

  /** 选中当前 Stash 内的指定文件并加载预览 */
  async function selectPreviewFile(
    repoPath: string | null,
    source?: StashFileSource | null,
  ): Promise<StashDetailResponse | null> {
    if (disposed || state.selectedStashOid === null) {
      return null;
    }
    return await loadDetailInternal({
      stashOid: state.selectedStashOid,
      previewPath: repoPath,
      previewSource: repoPath !== null ? (source ?? null) : null,
    });
  }

  /** 在 `Worktree` 与 `IndexOnly` 预览来源之间显式切换并重拉预览 */
  async function switchPreviewSource(
    source: 'Worktree' | 'IndexOnly',
  ): Promise<StashDetailResponse | null> {
    if (disposed || state.selectedStashOid === null) {
      return null;
    }
    const targetPath =
      state.selectedPreviewPath ??
      state.detail?.preview?.repoPath ??
      state.detail?.files[0]?.repoPath ??
      null;
    if (targetPath === null) {
      return null;
    }
    return await loadDetailInternal({
      stashOid: state.selectedStashOid,
      previewPath: targetPath,
      previewSource: source,
    });
  }

  /** 清空全部状态并递增会话令牌作废在途请求 */
  function clear(): void {
    if (disposed) {
      return;
    }
    emit({
      ...state,
      repoId: null,
      selectionGeneration: 0,
      sessionToken: state.sessionToken + 1,
      entries: [],
      stateVersion: null,
      loadingList: false,
      listError: null,
      selectedStashOid: null,
      detail: null,
      loadingDetail: false,
      detailError: null,
      selectedPreviewPath: null,
      selectedPreviewSource: null,
      activeListRequestId: null,
      activeDetailRequestId: null,
    });
  }

  function dispose(): void {
    disposed = true;
    listeners.clear();
  }

  return {
    getState: () => state,
    subscribe: (listener) => {
      listeners.add(listener);
      return () => {
        listeners.delete(listener);
      };
    },
    setContext,
    refreshList,
    selectStash,
    selectPreviewFile,
    switchPreviewSource,
    clear,
    dispose,
  };
}
