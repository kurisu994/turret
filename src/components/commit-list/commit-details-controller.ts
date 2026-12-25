
// 提交详情与文件 Diff 控制器（Parent 切换、分片展开与多维度竞态保护）
import { normalizeCommandError, type CommandError } from '$lib/ipc';
import type {
  DiffChunkSlice,
  DiffLine,
  DiffRequest,
  DiffResponse,
} from '$lib/ipc';
import {
  type CommitDetailRequest,
  type CommitDetailResponse,
  type CommitParentSummary,
} from '$lib/ipc_m11';
import {
  defaultCommitDetailFetcher,
  defaultCommitDiffFetcher,
  defaultReleaseCommitPreview,
  extractDiffPreviewHandles,
  makeChunkKey,
  mergeCommitDiffChunkResponse,
} from './commit-details-diff';
import {
  normalizeOptionalOid,
  normalizeVersion,
  validateCommitDetailResponse,
  validateCommitDiffResponse,
} from './commit-details-validation';
import { resolveCommitParents } from './commit-details-format';
import type {
  CommitDetailFetcher,
  CommitDetailValidationFailureReason,
  CommitDetailsController,
  CommitDetailsControllerOptions,
  CommitDetailsState,
  CommitDiffFetcher,
  CommitDiffValidationFailureReason,
  ExpectedCommitDetailContext,
  ExpectedCommitDiffContext,
  ImagePreviewReleaser,
} from './commit-details-types';

/**
 * 创建提交详情与文件 Diff 控制器：
 * - 统一管理详情请求序号 (`detailSeq`)、Diff 请求序号 (`diffSeq`) 与上下文代数 (`generation`)；
 * - 任何迟到的旧提交、旧 Parent、旧文件或跨仓响应一律丢弃并回收其图片预览句柄；
 * - 切换 Parent 后按新 parentOid 重算变更文件列表并重新拉取所选文件的 `basis:'Commit'` Diff；
 * - 切仓或 commitOid 为空时立即清空全部状态。
 */
/**
 * 创建提交详情与文件 Diff 控制器：
 * - 统一管理详情请求序号 (detailSeq)、Diff 请求序号 (diffSeq) 与上下文代数 (generation)；
 * - 任何迟到的旧提交、旧 Parent、旧文件或跨仓响应一律丢弃并回收其图片预览句柄；
 * - 切换 Parent 后按新 parentOid 重算变更文件列表并重新拉取所选文件的 basis:'Commit' Diff；
 * - 切仓或 commitOid 为空时立即清空全部状态。
 */
export function createCommitDetailsController(
  options: CommitDetailsControllerOptions = {},
): CommitDetailsController {
  const detailFetcher: CommitDetailFetcher =
    options.detailFetcher ?? defaultCommitDetailFetcher;
  const diffFetcher: CommitDiffFetcher =
    options.diffFetcher ?? defaultCommitDiffFetcher;
  const releasePreviewFn: ImagePreviewReleaser =
    options.releasePreview ?? defaultReleaseCommitPreview;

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

  let selectedFilePath: string | null = null;
  let ignoreWhitespace = options.initialIgnoreWhitespace ?? false;
  let baseDiff: DiffResponse | null = null;
  let activeDiff: DiffResponse | null = null;
  let expandedChunks: ReadonlyMap<string, readonly DiffLine[]> = new Map();
  let expandingChunkKeys: ReadonlySet<string> = new Set();
  let chunkErrors: ReadonlyMap<string, CommandError> = new Map();
  let diffLoading = false;
  let diffError: CommandError | null = null;

  let generation = 1;
  let detailSeq = 0;
  let diffSeq = 0;
  let chunkRequestSeq = 0;
  let activeDetailPending: ExpectedCommitDetailContext | null = null;
  let activeDiffPending: ExpectedCommitDiffContext | null = null;

  let droppedStaleDetailCount = 0;
  let lastDroppedDetailReason: CommitDetailValidationFailureReason | null = null;
  let droppedStaleDiffCount = 0;
  let lastDroppedDiffReason: CommitDiffValidationFailureReason | null = null;

  const releasedPreviewHandleSet = new Set<string>();
  const releasedPreviewHandles: string[] = [];
  let disposed = false;

  const listeners = new Set<(state: CommitDetailsState) => void>();
  if (options.onChange) {
    listeners.add(options.onChange);
  }

  async function releaseHandleOnce(
    handle: string,
    ctx?: { repoId?: string },
  ): Promise<void> {
    const normalized = handle.trim();
    if (normalized.length === 0 || releasedPreviewHandleSet.has(normalized)) {
      return;
    }
    releasedPreviewHandleSet.add(normalized);
    releasedPreviewHandles.push(normalized);
    try {
      await releasePreviewFn(normalized, ctx);
    } catch {
      // 忽略释放回调异常
    }
  }

  function releaseDiffHandles(
    targetDiff: DiffResponse | null,
    keepDiff: DiffResponse | null,
  ): void {
    if (targetDiff === null) {
      return;
    }
    const keepSet = new Set<string>(extractDiffPreviewHandles(keepDiff));
    for (const handle of extractDiffPreviewHandles(targetDiff)) {
      if (!keepSet.has(handle)) {
        void releaseHandleOnce(handle, { repoId: targetDiff.repoId });
      }
    }
  }

  function snapshotState(): CommitDetailsState {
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
      selectedFilePath,
      ignoreWhitespace,
      activeDiff,
      expandedChunks,
      expandingChunkKeys,
      chunkErrors,
      diffLoading,
      diffError,
      generation,
      detailSeq,
      diffSeq,
      activeDetailRequestId: activeDetailPending?.requestId ?? null,
      activeDiffRequestId: activeDiffPending?.requestId ?? null,
      droppedStaleDetailCount,
      lastDroppedDetailReason,
      droppedStaleDiffCount,
      lastDroppedDiffReason,
      releasedPreviewHandles: [...releasedPreviewHandles],
    };
  }

  function emitChange(): void {
    const snap = snapshotState();
    for (const listener of listeners) {
      listener(snap);
    }
  }

  function resetChunkState(): void {
    expandedChunks = new Map();
    expandingChunkKeys = new Set();
    chunkErrors = new Map();
  }

  function clearDiffStateOnly(): void {
    diffSeq += 1;
    activeDiffPending = null;
    releaseDiffHandles(activeDiff, null);
    baseDiff = null;
    activeDiff = null;
    resetChunkState();
    diffLoading = false;
    diffError = null;
  }

  function resetAllContent(): void {
    detailSeq += 1;
    diffSeq += 1;
    activeDetailPending = null;
    activeDiffPending = null;
    releaseDiffHandles(activeDiff, null);
    detail = null;
    detailLoading = false;
    detailError = null;
    availableParents = [];
    requestedParentOid = null;
    selectedParentOid = null;
    selectedFilePath = null;
    baseDiff = null;
    activeDiff = null;
    resetChunkState();
    diffLoading = false;
    diffError = null;
  }

  async function fetchFileDiff(params: {
    repoPath: string;
  }): Promise<DiffResponse | null> {
    if (disposed || repoId === null || commitOid === null || params.repoPath.length === 0) {
      return null;
    }

    const capturedGeneration = generation;
    diffSeq += 1;
    const capturedDiffSeq = diffSeq;
    const capturedRepoId = repoId;
    const capturedCommitOid = commitOid;
    const capturedParentOid = selectedParentOid;
    const capturedIgnoreWhitespace = ignoreWhitespace;
    const capturedStateVersion = stateVersion;
    const capturedIndexVersion = indexVersion;
    const requestId = `commit-diff-${capturedGeneration}-${capturedDiffSeq}`;

    const expected: ExpectedCommitDiffContext = {
      repoId: capturedRepoId,
      commitOid: capturedCommitOid,
      parentOid: capturedParentOid,
      repoPath: params.repoPath,
      ignoreWhitespace: capturedIgnoreWhitespace,
      stateVersion: capturedStateVersion,
      indexVersion: capturedIndexVersion,
      requestId,
      diffSeq: capturedDiffSeq,
      generation: capturedGeneration,
      hunkIndex: null,
      chunkIndex: 0,
    };

    activeDiffPending = expected;
    releaseDiffHandles(activeDiff, null);
    baseDiff = null;
    activeDiff = null;
    resetChunkState();
    diffLoading = true;
    diffError = null;
    emitChange();

    const requestPayload: DiffRequest = {
      repoId: capturedRepoId,
      repoPath: params.repoPath,
      basis: 'Commit',
      ignoreWhitespace: capturedIgnoreWhitespace,
      stateVersion: capturedStateVersion,
      indexVersion: capturedIndexVersion,
      requestId,
      commitOid: capturedCommitOid,
      parentOid: capturedParentOid,
    };

    try {
      const response = await diffFetcher(requestPayload);

      // 竞态检查 1：组件销毁、上下文切走、或已有更新的 Diff 请求覆盖
      if (disposed) {
        releaseDiffHandles(response, activeDiff);
        droppedStaleDiffCount += 1;
        lastDroppedDiffReason = 'disposed';
        return null;
      }
      if (capturedGeneration !== generation) {
        releaseDiffHandles(response, activeDiff);
        droppedStaleDiffCount += 1;
        lastDroppedDiffReason = 'generation_mismatch';
        emitChange();
        return null;
      }
      if (
        capturedDiffSeq !== diffSeq ||
        activeDiffPending === null ||
        activeDiffPending.requestId !== requestId
      ) {
        releaseDiffHandles(response, activeDiff);
        droppedStaleDiffCount += 1;
        lastDroppedDiffReason = 'superseded_request';
        emitChange();
        return null;
      }

      // 竞态检查 2：严格校验响应体 (repoId, basis:'Commit', commitOid, parentOid, repoPath, requestId)
      const validation = validateCommitDiffResponse(response, expected);
      if (!validation.valid) {
        releaseDiffHandles(response, activeDiff);
        droppedStaleDiffCount += 1;
        lastDroppedDiffReason = validation.reason;
        diffLoading = false;
        activeDiffPending = null;
        emitChange();
        return null;
      }

      releaseDiffHandles(activeDiff, response);
      baseDiff = response;
      activeDiff = response;
      resetChunkState();
      diffLoading = false;
      diffError = null;
      activeDiffPending = null;
      emitChange();
      return response;
    } catch (err) {
      if (disposed) {
        droppedStaleDiffCount += 1;
        lastDroppedDiffReason = 'disposed';
        return null;
      }
      if (capturedGeneration !== generation) {
        droppedStaleDiffCount += 1;
        lastDroppedDiffReason = 'generation_mismatch';
        emitChange();
        return null;
      }
      if (
        capturedDiffSeq !== diffSeq ||
        activeDiffPending === null ||
        activeDiffPending.requestId !== requestId
      ) {
        droppedStaleDiffCount += 1;
        lastDroppedDiffReason = 'superseded_request';
        emitChange();
        return null;
      }

      diffLoading = false;
      activeDiffPending = null;
      diffError = normalizeCommandError(err);
      emitChange();
      return null;
    }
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
      const candidatePath = preferredFilePath ?? selectedFilePath;
      const nextFilePath =
        candidatePath !== null &&
        response.files.some((file) => file.repoPath === candidatePath)
          ? candidatePath
          : response.files.length > 0
            ? response.files[0].repoPath
            : null;
      selectedFilePath = nextFilePath;

      if (nextFilePath === null) {
        clearDiffStateOnly();
        emitChange();
        return response;
      }

      emitChange();
      void fetchFileDiff({ repoPath: nextFilePath });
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
      params !== null && typeof params.repoId === 'string' && params.repoId.trim().length > 0
        ? params.repoId.trim()
        : null;
    const nextCommitOid =
      nextRepoId !== null && params !== null ? normalizeOptionalOid(params.commitOid) : null;
    const hasExplicitParent = params !== null && params.parentOid !== undefined;
    const nextParentOid = hasExplicitParent ? normalizeOptionalOid(params.parentOid) : null;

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
        activeDiff === null &&
        !detailLoading &&
        !diffLoading &&
        detailError === null &&
        diffError === null;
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
    const previousSelectedFilePath = selectedFilePath;
    if (detail !== null) {
      availableParents = resolveCommitParents(detail);
    }
    generation += 1;
    detailSeq += 1;
    activeDetailPending = null;
    clearDiffStateOnly();
    detail = null;
    selectedParentOid = null;
    selectedFilePath = null;
    requestedParentOid = normalizedNext;
    detailError = null;
    emitChange();

    return await fetchDetail(normalizedNext, previousSelectedFilePath);
  }

  async function selectFile(repoPath: string | null): Promise<DiffResponse | null> {
    if (disposed || repoId === null || commitOid === null) {
      return null;
    }
    const nextPath =
      typeof repoPath === 'string' && repoPath.length > 0 ? repoPath : null;
    if (nextPath === null) {
      selectedFilePath = null;
      clearDiffStateOnly();
      emitChange();
      return null;
    }
    if (
      selectedFilePath === nextPath &&
      (diffLoading || (activeDiff !== null && activeDiff.repoPath === nextPath))
    ) {
      return activeDiff;
    }
    selectedFilePath = nextPath;
    clearDiffStateOnly();
    emitChange();
    return await fetchFileDiff({ repoPath: nextPath });
  }

  async function setIgnoreWhitespace(nextValue: boolean): Promise<DiffResponse | null> {
    if (ignoreWhitespace === nextValue) {
      return activeDiff;
    }
    ignoreWhitespace = nextValue;
    if (selectedFilePath === null || repoId === null || commitOid === null) {
      emitChange();
      return null;
    }
    clearDiffStateOnly();
    emitChange();
    return await fetchFileDiff({ repoPath: selectedFilePath });
  }

  async function expandChunk(slice: DiffChunkSlice): Promise<DiffResponse | null> {
    if (
      disposed ||
      repoId === null ||
      commitOid === null ||
      selectedFilePath === null ||
      baseDiff === null
    ) {
      return null;
    }

    const chunkKey = makeChunkKey(slice.hunkIndex, slice.chunkIndex);
    if (expandedChunks.has(chunkKey) || expandingChunkKeys.has(chunkKey)) {
      return activeDiff;
    }

    const capturedGeneration = generation;
    const capturedDiffSeq = diffSeq;
    const capturedBaseDiff = baseDiff;
    const capturedRepoId = capturedBaseDiff.repoId;
    const capturedCommitOid = normalizeOptionalOid(capturedBaseDiff.commitOid) ?? commitOid;
    const capturedParentOid = normalizeOptionalOid(capturedBaseDiff.parentOid);
    const capturedRepoPath = capturedBaseDiff.repoPath;
    const capturedIgnoreWhitespace = capturedBaseDiff.ignoreWhitespace;
    const capturedStateVersion = capturedBaseDiff.stateVersion;
    const capturedIndexVersion = capturedBaseDiff.indexVersion;

    chunkRequestSeq += 1;
    const requestId = `commit-diff-chunk-${capturedGeneration}-${capturedDiffSeq}-${chunkRequestSeq}`;

    const expected: ExpectedCommitDiffContext = {
      repoId: capturedRepoId,
      commitOid: capturedCommitOid,
      parentOid: capturedParentOid,
      repoPath: capturedRepoPath,
      ignoreWhitespace: capturedIgnoreWhitespace,
      stateVersion: capturedStateVersion,
      indexVersion: capturedIndexVersion,
      requestId,
      diffSeq: capturedDiffSeq,
      generation: capturedGeneration,
      hunkIndex: slice.hunkIndex,
      chunkIndex: slice.chunkIndex,
      expectedSourceFingerprint: capturedBaseDiff.sourceFingerprint,
    };

    const nextExpanding = new Set(expandingChunkKeys);
    nextExpanding.add(chunkKey);
    expandingChunkKeys = nextExpanding;

    if (chunkErrors.has(chunkKey)) {
      const nextErrors = new Map(chunkErrors);
      nextErrors.delete(chunkKey);
      chunkErrors = nextErrors;
    }
    emitChange();

    const requestPayload: DiffRequest = {
      repoId: capturedRepoId,
      repoPath: capturedRepoPath,
      basis: 'Commit',
      ignoreWhitespace: capturedIgnoreWhitespace,
      stateVersion: capturedStateVersion,
      indexVersion: capturedIndexVersion,
      requestId,
      commitOid: capturedCommitOid,
      parentOid: capturedParentOid,
      hunkIndex: slice.hunkIndex,
      chunkIndex: slice.chunkIndex,
    };

    try {
      const response = await diffFetcher(requestPayload);

      if (disposed) {
        releaseDiffHandles(response, activeDiff);
        droppedStaleDiffCount += 1;
        lastDroppedDiffReason = 'disposed';
        return null;
      }
      if (capturedGeneration !== generation) {
        releaseDiffHandles(response, activeDiff);
        droppedStaleDiffCount += 1;
        lastDroppedDiffReason = 'generation_mismatch';
        emitChange();
        return null;
      }
      if (capturedDiffSeq !== diffSeq) {
        releaseDiffHandles(response, activeDiff);
        droppedStaleDiffCount += 1;
        lastDroppedDiffReason = 'superseded_request';
        emitChange();
        return null;
      }
      if (
        baseDiff === null ||
        baseDiff.sourceFingerprint !== capturedBaseDiff.sourceFingerprint ||
        baseDiff.repoPath !== capturedRepoPath ||
        normalizeOptionalOid(baseDiff.parentOid) !== capturedParentOid
      ) {
        releaseDiffHandles(response, activeDiff);
        droppedStaleDiffCount += 1;
        lastDroppedDiffReason = 'source_fingerprint_mismatch';
        const cleanedExpanding = new Set(expandingChunkKeys);
        cleanedExpanding.delete(chunkKey);
        expandingChunkKeys = cleanedExpanding;
        emitChange();
        return null;
      }

      const validation = validateCommitDiffResponse(response, expected);
      if (!validation.valid) {
        releaseDiffHandles(response, activeDiff);
        droppedStaleDiffCount += 1;
        lastDroppedDiffReason = validation.reason;
        const cleanedExpanding = new Set(expandingChunkKeys);
        cleanedExpanding.delete(chunkKey);
        expandingChunkKeys = cleanedExpanding;
        emitChange();
        return null;
      }

      // 增量合并单分片响应到初始大 Diff 基准目录，绝不覆盖其余 Hunk（R1-P1-14）
      const nextExpanded = new Map(expandedChunks);
      nextExpanded.set(chunkKey, response.lines);
      expandedChunks = nextExpanded;

      const cleanedExpanding = new Set(expandingChunkKeys);
      cleanedExpanding.delete(chunkKey);
      expandingChunkKeys = cleanedExpanding;

      activeDiff = mergeCommitDiffChunkResponse(baseDiff, response, expandedChunks);
      emitChange();
      return activeDiff;
    } catch (err) {
      if (disposed) {
        droppedStaleDiffCount += 1;
        lastDroppedDiffReason = 'disposed';
        return null;
      }
      if (capturedGeneration !== generation) {
        droppedStaleDiffCount += 1;
        lastDroppedDiffReason = 'generation_mismatch';
        emitChange();
        return null;
      }
      if (capturedDiffSeq !== diffSeq) {
        droppedStaleDiffCount += 1;
        lastDroppedDiffReason = 'superseded_request';
        emitChange();
        return null;
      }

      const cleanedExpanding = new Set(expandingChunkKeys);
      cleanedExpanding.delete(chunkKey);
      expandingChunkKeys = cleanedExpanding;

      const nextErrors = new Map(chunkErrors);
      nextErrors.set(chunkKey, normalizeCommandError(err));
      chunkErrors = nextErrors;
      emitChange();
      return null;
    }
  }

  async function reloadDetail(): Promise<CommitDetailResponse | null> {
    if (disposed || repoId === null || commitOid === null) {
      return null;
    }
    const targetParent = requestedParentOid ?? selectedParentOid;
    const previousSelectedFilePath = selectedFilePath;
    if (detail !== null) {
      availableParents = resolveCommitParents(detail);
    }
    generation += 1;
    detailSeq += 1;
    activeDetailPending = null;
    clearDiffStateOnly();
    detail = null;
    selectedParentOid = null;
    selectedFilePath = null;
    detailError = null;
    emitChange();
    return await fetchDetail(targetParent, previousSelectedFilePath);
  }

  async function reloadDiff(): Promise<DiffResponse | null> {
    if (disposed || repoId === null || commitOid === null || selectedFilePath === null) {
      return null;
    }
    return await fetchFileDiff({ repoPath: selectedFilePath });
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
    diffSeq += 1;
    activeDetailPending = null;
    activeDiffPending = null;
    releaseDiffHandles(activeDiff, null);
    baseDiff = null;
    activeDiff = null;
    resetChunkState();
    listeners.clear();
  }

  return {
    getState: snapshotState,
    subscribe,
    setCommit,
    syncVersions,
    selectParent,
    selectFile,
    setIgnoreWhitespace,
    expandChunk,
    reloadDetail,
    reloadDiff,
    releasePreviewHandle: releaseHandleOnce,
    clear,
    dispose,
  };
}
