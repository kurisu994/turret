
// 提交 Diff 分片增量合并、默认拉取器与图片预览句柄释放纯逻辑
import {
  IPC_COMMANDS,
  getIpcTransportAdapter,
  invokeCommand,
  isTauriRuntime,
  type CommandError,
  type DiffChunkSlice,
  type DiffLine,
  type DiffRequest,
  type DiffResponse,
} from '$lib/ipc';
import {
  repoGetCommitDetail,
  validateCommitDiffRequest,
  type CommitDetailRequest,
  type CommitDetailResponse,
} from '$lib/ipc_m11';
/** 生成稳定的 Hunk/Chunk 索引键 */
export function makeChunkKey(hunkIndex: number, chunkIndex: number): string {
  return `${hunkIndex}:${chunkIndex}`;
}

/** 从 DiffResponse 中提取所有非空且去重的 old/new 图片预览句柄 */
export function extractDiffPreviewHandles(diff: DiffResponse | null): string[] {
  if (diff === null || diff.imageDiff === null) {
    return [];
  }
  const handles: string[] = [];
  const oldHandle = diff.imageDiff.oldSide?.previewHandle;
  if (typeof oldHandle === 'string' && oldHandle.trim().length > 0) {
    handles.push(oldHandle.trim());
  }
  const newHandle = diff.imageDiff.newSide?.previewHandle;
  if (typeof newHandle === 'string' && newHandle.trim().length > 0) {
    const normalized = newHandle.trim();
    if (!handles.includes(normalized)) {
      handles.push(normalized);
    }
  }
  return handles;
}

/**
 * 将单分片 Commit Diff 响应增量合并回初始基准 Diff（R1-P1-14）：
 * - 完整保留基准 Diff 的全部 Hunk/Chunk 目录与 summaryOnly 标志，绝不用单 Hunk 响应覆盖整个 activeDiff；
 * - 按 (hunkIndex, chunkIndex) 原地刷新对应分片元数据并升序排列；
 * - 汇总所有已展开分片的 lines，使读取 expandedChunks 或 activeDiff.lines 的消费方均保持一致。
 */
export function mergeCommitDiffChunkResponse(
  baseDiff: DiffResponse,
  chunkResponse: DiffResponse,
  expandedChunks: ReadonlyMap<string, readonly DiffLine[]>,
): DiffResponse {
  const sliceMap = new Map<string, DiffChunkSlice>();
  for (const slice of baseDiff.chunks) {
    sliceMap.set(makeChunkKey(slice.hunkIndex, slice.chunkIndex), slice);
  }
  for (const slice of chunkResponse.chunks) {
    const key = makeChunkKey(slice.hunkIndex, slice.chunkIndex);
    if (sliceMap.has(key) || baseDiff.chunks.length === 0) {
      sliceMap.set(key, slice);
    }
  }
  const mergedChunks = [...sliceMap.values()].sort((a, b) =>
    a.hunkIndex !== b.hunkIndex ? a.hunkIndex - b.hunkIndex : a.chunkIndex - b.chunkIndex,
  );

  const mergedLines: DiffLine[] = [];
  if (baseDiff.summaryOnly) {
    for (const slice of mergedChunks) {
      const loaded = expandedChunks.get(makeChunkKey(slice.hunkIndex, slice.chunkIndex));
      if (loaded !== undefined && loaded.length > 0) {
        mergedLines.push(...loaded);
      }
    }
  } else {
    mergedLines.push(...baseDiff.lines);
  }

  const uniqueHunkCount = new Set(mergedChunks.map((slice) => slice.hunkIndex)).size;

  return {
    ...baseDiff,
    chunks: mergedChunks,
    lines: mergedLines,
    hunkCount: Math.max(baseDiff.hunkCount, uniqueHunkCount),
  };
}

/** 默认提交详情拉取器：统一经由 $lib/ipc_m11 调用 repoGetCommitDetail */
export function defaultCommitDetailFetcher(
  request: CommitDetailRequest,
): Promise<CommitDetailResponse> {
  return repoGetCommitDetail(request);
}

/** 默认提交文件 Diff 拉取器：前置执行 11P 冻结校验后经 $lib/ipc 调用 repo_get_diff */
export async function defaultCommitDiffFetcher(
  request: DiffRequest,
): Promise<DiffResponse> {
  const validation = validateCommitDiffRequest(request);
  if (!validation.ok) {
    const err: CommandError = {
      code: 'InvalidInput',
      message: `${IPC_COMMANDS.REPO_GET_DIFF} 参数校验失败：${validation.errors.join('；')}`,
      retryable: false,
      details: {
        command: IPC_COMMANDS.REPO_GET_DIFF,
        errors: validation.errors,
      },
    };
    throw err;
  }
  return await invokeCommand(IPC_COMMANDS.REPO_GET_DIFF, { request });
}

/** 默认图片预览句柄释放器：非 Tauri 运行时安全静默忽略 */
export async function defaultReleaseCommitPreview(
  previewHandle: string,
  ctx?: { repoId?: string },
): Promise<void> {
  if (typeof previewHandle !== 'string' || previewHandle.trim().length === 0) {
    return;
  }
  if (!isTauriRuntime() && getIpcTransportAdapter() === null) {
    return;
  }
  try {
    await invokeCommand(IPC_COMMANDS.ACTION_DISPATCH, {
      actionId: `media.release:${previewHandle}`,
      repoId: ctx?.repoId ?? null,
    });
  } catch {
    // 句柄释放失败不阻断提交详情切换流程
  }
}
