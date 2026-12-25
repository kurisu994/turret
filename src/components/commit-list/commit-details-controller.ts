// 提交详情与父节点切换控制器：管理详情请求竞态保护、Parent 原子切换并组合文件 Diff 会话
import { normalizeCommandError, type CommandError } from '$lib/ipc';
import type {
  CommitDetailRequest,
  CommitDetailResponse,
  CommitParentSummary,
} from '$lib/ipc_m11';
import { defaultCommitDetailFetcher } from './commit-details-diff';
import {
  normalizeOptionalOid,
  normalizeVersion,
  validateCommitDetailResponse,
} from './commit-details-validation';
import { resolveCommitParents } from './commit-details-format';
import { createCommitDetailsDiffSession } from './commit-details-diff-session';
import type {
  CommitDetailFetcher,
  CommitDetailValidationFailureReason,
  CommitDetailsController,
  CommitDetailsControllerOptions,
  CommitDetailsState,
  ExpectedCommitDetailContext,
} from './commit-details-types';

/**
 * 创建提交详情与文件 Diff 控制器：
 * - 统一管理详情请求序号 (`detailSeq`)、上下文代数 (`generation`) 与父节点切换原子性（R1-P1-13）；
 * - 委托文件 Diff 会话管理 `basis:'Commit'` Diff、单分片增量展开（R1-P1-14）与图片句柄回收；
 * - 切仓或 commitOid 为空时立即清空全部状态，迟到的旧提交/旧父节点/旧仓响应一律丢弃。
 */
export function createCommitDetailsController(
  options: CommitDetailsControllerOptions = {},
): CommitDetailsController {
  const detailFetcher: CommitDetailFetcher =
    options.detailFetcher ?? defaultCommitDetailFetcher;

  let repoId: string | null = null;
  let commitOid: string | null = null;
  let stateVersion = 0;
  let indexVersion = 0;

  let detail: CommitDetailResponse | null = null;
  let detailLoading = false;
  let detailError: CommandError | null = null;
  let availableParents: CommitParentSummary[] = [];
  let requestedParentOid: string | null = null;
  let selectedParentOid: string | null = null;

  let generation = 1;
  let detailSeq = 0;
  let activeDetailPending: ExpectedCommitDetailContext | null = null;
  let droppedStaleDetailCount = 0;
  let lastDroppedDetailReason: CommitDetailValidationFailureReason | null = null;
  let disposed = false;

  const listeners = new Set<(state: CommitDetailsState) => void>();
  if (options.onChange) {
    listeners.add(options.onChange);
  }

  const diffSession = createCommitDetailsDiffSession({
    diffFetcher: options.diffFetcher,
    releasePreview: options.releasePreview,
    initialIgnoreWhitespace: options.initialIgnoreWhitespace,
    isDisposed: () => disposed,
    getHostContext: () => ({
      repoId,
      commitOid,
      hasDetail: detail !== null,
      selectedParentOid,
      stateVersion,
      indexVersion,
      generation,
    }),
    onStateChange: () => {
      emitChange();
    },
  });

  function snapshotState(): CommitDetailsState {
    const diffSnapshot = diffSession.getSnapshot();
    return {
      repoId,
      commitOid,
      stateVersion,
      indexVersion,
      detail,
      detailLoading,
      detailError,
      availableParents: [...availableParents],
      requestedParentOid,
      selectedParentOid,
      selectedFilePath: diffSnapshot.selectedFilePath,
      ignoreWhitespace: diffSnapshot.ignoreWhitespace,
      activeDiff: diffSnapshot.activeDiff,
      expandedChunks: diffSnapshot.expandedChunks,
      expandingChunkKeys: diffSnapshot.expandingChunkKeys,
      chunkErrors: diffSnapshot.chunkErrors,
      diffLoading: diffSnapshot.diffLoading,
      diffError: diffSnapshot.diffError,
      generation,
      detailSeq,
      diffSeq: diffSnapshot.diffSeq,
      activeDetailRequestId: activeDetailPending?.requestId ?? null,
      activeDiffRequestId: diffSnapshot.activeDiffRequestId,
      droppedStaleDetailCount,
      lastDroppedDetailReason,
      droppedStaleDiffCount: diffSnapshot.droppedStaleDiffCount,
      lastDroppedDiffReason: diffSnapshot.lastDroppedDiffReason,
      releasedPreviewHandles: diffSnapshot.releasedPreviewHandles,
    };
  }

  function emitChange(): void {
    const snap = snapshotState();
    for (const listener of listeners) {
      listener(snap);
    }
  }

  function resetAllContent(): void {
    detailSeq += 1;
    activeDetailPending = null;
    detail = null;
    detailLoading = false;
    detailError = null;
    availableParents = [];
    requestedParentOid = null;
    selectedParentOid = null;
    diffSession.resetForNewCommit();
  }

  /**
   * 原子重置当前父节点视图但保留已知父节点候选列表（供切父或重试加载中使用，R1-P1-13），
   * 返回重置前已选中的文件路径以供新父节点文件集合沿用。
   */
  function resetForParentReload(): string | null {
    const previousSelectedFilePath = diffSession.getSelectedFilePath();
    if (detail !== null) {
      availableParents = resolveCommitParents(detail);
    }
    generation += 1;
    detailSeq += 1;
    activeDetailPending = null;
    diffSession.clearDiffStateOnly();
    diffSession.setSelectedFilePath(null);
    detail = null;
    selectedParentOid = null;
    detailError = null;
    return previousSelectedFilePath;
  }

  async function fetchDetail(
    targetParentOid: string | null,
    preferredFilePath: string | null = null,
  ): Promise<CommitDetailResponse | null> {
    if (disposed || repoId === null || commitOid === null) {
      return null;
    }

    const capturedGeneration = generation;
    detailSeq += 1;
    const capturedDetailSeq = detailSeq;
    const capturedRepoId = repoId;
    const capturedCommitOid = commitOid;
    const normalizedParent = normalizeOptionalOid(targetParentOid);
    const requestId = `commit-detail-${capturedGeneration}-${capturedDetailSeq}`;

    const expected: ExpectedCommitDetailContext = {
      repoId: capturedRepoId,
      commitOid: capturedCommitOid,
      requestedParentOid: normalizedParent,
      requestId,
      detailSeq: capturedDetailSeq,
      generation: capturedGeneration,
    };

    activeDetailPending = expected;
    requestedParentOid = normalizedParent;
    detailLoading = true;
    detailError = null;
    emitChange();

    const requestPayload: CommitDetailRequest = {
      repoId: capturedRepoId,
      commitOid: capturedCommitOid,
      parentOid: normalizedParent,
      requestId,
    };

    try {
      const response = await detailFetcher(requestPayload);

      // 竞态检查 1：销毁、跨仓/切提交/切父节点代数变更或已被更新请求覆盖
      if (disposed) {
        droppedStaleDetailCount += 1;
        lastDroppedDetailReason = 'disposed';
        return null;
      }
      if (capturedGeneration !== generation) {
        droppedStaleDetailCount += 1;
        lastDroppedDetailReason = 'generation_mismatch';
        emitChange();
        return null;
      }
      if (
        capturedDetailSeq !== detailSeq ||
        activeDetailPending === null ||
        activeDetailPending.requestId !== requestId
      ) {
        droppedStaleDetailCount += 1;
        lastDroppedDetailReason = 'superseded_request';
        emitChange();
        return null;
      }

      // 竞态检查 2：严格校验响应体 (repoId, commitOid, selectedParentOid, requestId)
      const validation = validateCommitDetailResponse(response, expected);
      if (!validation.valid) {
        droppedStaleDetailCount += 1;
        lastDroppedDetailReason = validation.reason;
        detailLoading = false;
        activeDetailPending = null;
        emitChange();
        return null;
      }

      // 原子落盘：Parent 选择、提交详情与文件列表作为一个一致快照提交（R1-P1-13）
      const resolvedParent = normalizeOptionalOid(response.selectedParentOid);
      detail = response;
      selectedParentOid = resolvedParent;
      requestedParentOid = resolvedParent;
      availableParents = resolveCommitParents(response);
      detailLoading = false;
      detailError = null;
      activeDetailPending = null;

      // 保留新文件列表中仍存在的原选中路径，否则默认选中首文件以展示 Diff
      const candidatePath = preferredFilePath ?? diffSession.getSelectedFilePath();
      const nextFilePath =
        candidatePath !== null &&
        response.files.some((file) => file.repoPath === candidatePath)
          ? candidatePath
          : response.files.length > 0
            ? response.files[0].repoPath
            : null;
      diffSession.setSelectedFilePath(nextFilePath);

      if (nextFilePath === null) {
        diffSession.clearDiffStateOnly();
        emitChange();
        return response;
      }

      emitChange();
      void diffSession.fetchFileDiff({ repoPath: nextFilePath });
      return response;
    } catch (err) {
      if (disposed) {
        droppedStaleDetailCount += 1;
        lastDroppedDetailReason = 'disposed';
        return null;
      }
      if (capturedGeneration !== generation) {
        droppedStaleDetailCount += 1;
        lastDroppedDetailReason = 'generation_mismatch';
        emitChange();
        return null;
      }
      if (
        capturedDetailSeq !== detailSeq ||
        activeDetailPending === null ||
        activeDetailPending.requestId !== requestId
      ) {
        droppedStaleDetailCount += 1;
        lastDroppedDetailReason = 'superseded_request';
        emitChange();
        return null;
      }

      detailLoading = false;
      activeDetailPending = null;
      detailError = normalizeCommandError(err);
      emitChange();
      return null;
    }
  }

  async function setCommit(
    params: {
      repoId: string | null;
      commitOid: string | null;
      parentOid?: string | null;
      stateVersion?: number;
      indexVersion?: number;
    } | null,
    setOptions: { autoFetch?: boolean } = {},
  ): Promise<CommitDetailResponse | null> {
    const nextRepoId =
      params !== null &&
      typeof params.repoId === 'string' &&
      params.repoId.trim().length > 0
        ? params.repoId.trim()
        : null;
    const nextCommitOid =
      nextRepoId !== null && params !== null
        ? normalizeOptionalOid(params.commitOid)
        : null;
    const hasExplicitParent = params !== null && params.parentOid !== undefined;
    const nextParentOid = hasExplicitParent
      ? normalizeOptionalOid(params.parentOid)
      : null;

    if (params !== null) {
      if (params.stateVersion !== undefined) {
        stateVersion = normalizeVersion(params.stateVersion, stateVersion);
      }
      if (params.indexVersion !== undefined) {
        indexVersion = normalizeVersion(params.indexVersion, indexVersion);
      }
    }

    // 空仓库或空提交：幂等清空状态并作废所有旧在途请求
    if (nextRepoId === null || nextCommitOid === null) {
      const alreadyEmpty =
        repoId === nextRepoId &&
        commitOid === null &&
        detail === null &&
        diffSession.isEmptyIdle() &&
        !detailLoading &&
        detailError === null;
      if (alreadyEmpty) {
        return null;
      }
      generation += 1;
      repoId = nextRepoId;
      commitOid = null;
      resetAllContent();
      emitChange();
      return null;
    }

    const sameRepoAndCommit =
      repoId === nextRepoId && commitOid === nextCommitOid;
    const sameParent =
      !hasExplicitParent ||
      nextParentOid === (requestedParentOid ?? selectedParentOid);

    if (sameRepoAndCommit && sameParent && (detail !== null || detailLoading)) {
      return detail;
    }

    generation += 1;
    repoId = nextRepoId;
    commitOid = nextCommitOid;
    resetAllContent();
    requestedParentOid = nextParentOid;
    // 未加载成功前绝不提前写入 selectedParentOid，保持 Parent 与详情/文件集合原子一致（R1-P1-13）
    selectedParentOid = null;
    emitChange();

    if (setOptions.autoFetch === false) {
      return null;
    }
    return await fetchDetail(nextParentOid);
  }

  function syncVersions(nextStateVersion: number, nextIndexVersion: number): void {
    stateVersion = normalizeVersion(nextStateVersion, stateVersion);
    indexVersion = normalizeVersion(nextIndexVersion, indexVersion);
  }

  async function selectParent(
    nextParentOidInput: string | null,
  ): Promise<CommitDetailResponse | null> {
    if (disposed || repoId === null || commitOid === null) {
      return null;
    }
    const normalizedNext = normalizeOptionalOid(nextParentOidInput);
    if (
      normalizedNext === selectedParentOid &&
      !detailLoading &&
      detail !== null &&
      detailError === null
    ) {
      return detail;
    }

    // 切换 Parent 原子清空旧父节点的详情、文件集合与 Diff，防止请求中或失败时出现“新 Parent 配旧文件列表”（R1-P1-13）
    const previousSelectedFilePath = resetForParentReload();
    requestedParentOid = normalizedNext;
    emitChange();

    return await fetchDetail(normalizedNext, previousSelectedFilePath);
  }

  async function reloadDetail(): Promise<CommitDetailResponse | null> {
    if (disposed || repoId === null || commitOid === null) {
      return null;
    }
    const targetParent = requestedParentOid ?? selectedParentOid;
    const previousSelectedFilePath = resetForParentReload();
    emitChange();
    return await fetchDetail(targetParent, previousSelectedFilePath);
  }

  function clear(): void {
    generation += 1;
    repoId = null;
    commitOid = null;
    resetAllContent();
    emitChange();
  }

  function subscribe(listener: (state: CommitDetailsState) => void): () => void {
    listeners.add(listener);
    return () => {
      listeners.delete(listener);
    };
  }

  function dispose(): void {
    if (disposed) {
      return;
    }
    disposed = true;
    generation += 1;
    detailSeq += 1;
    activeDetailPending = null;
    diffSession.dispose();
    listeners.clear();
  }

  return {
    getState: snapshotState,
    subscribe,
    setCommit,
    syncVersions,
    selectParent,
    selectFile: diffSession.selectFile,
    setIgnoreWhitespace: diffSession.setIgnoreWhitespace,
    expandChunk: diffSession.expandChunk,
    reloadDetail,
    reloadDiff: diffSession.reloadDiff,
    releasePreviewHandle: diffSession.releasePreviewHandle,
    clear,
    dispose,
  };
}
