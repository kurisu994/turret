<script module lang="ts">
  // 提交详情与 Diff 纯逻辑、类型和控制器统一由同目录 TS 模块提供，组件仅保留展示与交互接线
  export type {
    CommitDetailFetcher,
    CommitDiffFetcher,
    CommitDetailValidationFailureReason,
    CommitDetailValidationResult,
    CommitDiffValidationFailureReason,
    CommitDiffValidationResult,
    ExpectedCommitDetailContext,
    ExpectedCommitDiffContext,
    CommitParentMode,
    CommitFileStatusBadge,
    CommitDetailsState,
    CommitDetailsControllerOptions,
    CommitDetailsController,
    CommitDetailsProps,
  } from './commit-details-types';
  export {
    resolveCommitParents,
    getCommitParentMode,
    getCommitFileStatusBadge,
    formatCommitDiffStats,
    formatCommitCopySummary,
  } from './commit-details-format';
  export {
    validateCommitDetailResponse,
    validateCommitDiffResponse,
  } from './commit-details-validation';
  export {
    mergeCommitDiffChunkResponse,
    defaultCommitDetailFetcher,
    defaultCommitDiffFetcher,
  } from './commit-details-diff';
  export { createCommitDetailsController } from './commit-details-controller';
  export {
    resolveCommitFileKindHint,
    resolveCommitFileListKeyAction,
    transitionCommitFileExpandOnClick,
    transitionCommitFileExpandOnKeyAction,
    resolveVisibleShaCopyFeedback,
    shouldCollapseCommitBody,
  } from './commit-details-view-model';
  export { evaluateLargeDiffSummary } from '../diff-viewer/diffViewerModel';
</script>

<script lang="ts">
  // 提交详情检视器组件：分层展示身份/引用/可复制 SHA、完整说明、父节点切换、按需展开文件清单与大 Diff 保护视图
  import { onDestroy, untrack } from 'svelte';
  import CommitDetailsHeader from './CommitDetailsHeader.svelte';
  import CommitDetailsStatePanels from './CommitDetailsStatePanels.svelte';
  import CommitDetailsFilesPane from './CommitDetailsFilesPane.svelte';
  import CommitDetailsDiffPane from './CommitDetailsDiffPane.svelte';
  import type {
    CommandError,
    DiffChunkSlice,
    DiffResponse,
  } from '$lib/ipc';
  import type {
    CommitDetailResponse,
    CommitFileEntry,
    CommitParentSummary,
  } from '$lib/ipc_m11';
  import type { HighlightedToken } from '../diff-viewer/shiki.worker';
  import {
    evaluateLargeDiffSummary,
    type LargeDiffSummaryEvaluation,
  } from '../diff-viewer/diffViewerModel';
  import type {
    CommitDetailsController,
    CommitDetailsProps,
    CommitDetailsState,
    CommitParentMode,
    DiffViewMode,
    DiffViewerController,
    ImagePreviewReleaser,
  } from './commit-details-types';
  import {
    formatCommitCopySummary,
    getCommitParentMode,
    resolveCommitParents,
  } from './commit-details-format';
  import { defaultReleaseCommitPreview, makeChunkKey } from './commit-details-diff';
  import { createCommitDetailsController } from './commit-details-controller';
  import { createCommitDetailsDiffViewerBridge } from './commit-details-bridge';
  import {
    createCommitDetailsPropSyncState,
    syncCommitDetailsIgnoreWhitespaceProp,
    syncCommitDetailsTargetProps,
  } from './commit-details-sync';
  import {
    createCopiedShaFeedback,
    createFailedShaCopyFeedback,
    createIdleShaCopyFeedback,
    hasDistinctCommitCommitter,
    resolveCommitDetailsIgnoreWhitespace,
    resolveCommitDetailsSelectedFilePath,
    resolveCommitDetailsSelectedParentOid,
    resolveCommitDetailsViewMode,
    resolveCommitFileListKeyAction,
    resolveVisibleShaCopyFeedback,
    transitionCommitFileExpandOnClick,
    type CommitShaCopyFeedback,
  } from './commit-details-view-model';
  import { normalizeCommitOid, parseCommitRefBadges } from './commit-list-refs';

  let {
    controller,
    repoId = undefined,
    commitOid = undefined,
    parentOid = undefined,
    stateVersion = 0,
    indexVersion = 0,
    detail = undefined,
    diff = undefined,
    refs = null,
    viewMode = undefined,
    ignoreWhitespace = undefined,
    theme = 'light',
    detailFetcher = undefined,
    diffFetcher = undefined,
    resolvePreview = undefined,
    releasePreview = undefined,
    previewSources = undefined,
    copyText = undefined,
    focus = undefined,
    onViewModeChange = undefined,
    onIgnoreWhitespaceChange = undefined,
    onParentChange = undefined,
    onSelectFile = undefined,
    onCopySha = undefined,
    imageSlot = undefined,
    metadataSlot = undefined,
    binarySlot = undefined,
    splitSlot = undefined,
  }: CommitDetailsProps = $props();

  let ownedController = $state<CommitDetailsController | null>(null);
  let controllerVersion = $state<number>(0);

  let localViewMode = $state<DiffViewMode>('unified');
  let localIgnoreWhitespace = $state<boolean>(false);
  let localSelectedFilePath = $state<string | null>(null);
  let isSelectedFileExpanded = $state<boolean>(true);
  let releasedCollapsedImageDiff = $state.raw<DiffResponse | null>(null);
  let isBodyExpanded = $state<boolean>(false);
  let revealedLargeDiffKeys = $state<ReadonlySet<string>>(new Set());
  let copyFeedback = $state<CommitShaCopyFeedback>(createIdleShaCopyFeedback());
  let copyResetTimer: ReturnType<typeof setTimeout> | null = null;
  let copySeq = 0;
  let componentAlive = true;

  const propSyncState = createCommitDetailsPropSyncState();

  const isViewModeControlled = $derived<boolean>(
    viewMode !== undefined && onViewModeChange !== undefined,
  );
  const isIgnoreWhitespaceControlled = $derived<boolean>(
    ignoreWhitespace !== undefined && onIgnoreWhitespaceChange !== undefined,
  );
  const shouldOwnController = $derived<boolean>(
    controller === undefined && detail === undefined,
  );

  function clearCopyFeedbackState(): void {
    copySeq += 1;
    if (copyResetTimer !== null) {
      clearTimeout(copyResetTimer);
      copyResetTimer = null;
    }
    copyFeedback = createIdleShaCopyFeedback();
  }

  onDestroy(() => {
    componentAlive = false;
    copySeq += 1;
    if (copyResetTimer !== null) {
      clearTimeout(copyResetTimer);
      copyResetTimer = null;
    }
  });

  // 客户端按需自建内部控制器，并在依赖实例变化或卸载时清理
  $effect(() => {
    if (!shouldOwnController) {
      ownedController = null;
      return;
    }
    const currentDetailFetcher = detailFetcher;
    const currentDiffFetcher = diffFetcher;
    const currentRelease = releasePreview;
    const initIw = untrack(() => ignoreWhitespace ?? false);
    const created = createCommitDetailsController({
      detailFetcher: currentDetailFetcher,
      diffFetcher: currentDiffFetcher,
      releasePreview: currentRelease,
      initialIgnoreWhitespace: initIw,
    });
    ownedController = created;
    return () => {
      created.dispose();
      if (ownedController === created) {
        ownedController = null;
      }
    };
  });

  const activeController = $derived<CommitDetailsController | null>(
    controller ?? ownedController,
  );

  // 订阅控制器状态快照变更
  $effect(() => {
    const current = activeController;
    if (current === null) {
      return;
    }
    const unsub = current.subscribe(() => {
      untrack(() => {
        controllerVersion += 1;
      });
    });
    untrack(() => {
      controllerVersion += 1;
    });
    return () => {
      unsub();
    };
  });

  // 同步外部仓库版本号到控制器，不打断同一不可变提交的已加载详情
  $effect(() => {
    const current = activeController;
    const nextStateVersion = stateVersion;
    const nextIndexVersion = indexVersion;
    if (current === null) {
      return;
    }
    untrack(() => {
      current.syncVersions(nextStateVersion, nextIndexVersion);
    });
  });

  // 同步外部 repoId / commitOid / parentOid 到控制器，切仓或空提交立即清空状态
  $effect(() => {
    const current = activeController;
    const hasRepoOrCommitProp = repoId !== undefined || commitOid !== undefined;
    const rawRepoId = repoId;
    const rawCommitOid = commitOid;
    const nextParentProp = parentOid;
    const currentStateVer = untrack(() => stateVersion);
    const currentIndexVer = untrack(() => indexVersion);

    untrack(() => {
      syncCommitDetailsTargetProps({
        current,
        state: propSyncState,
        hasRepoOrCommitProp,
        rawRepoId,
        rawCommitOid,
        nextParentProp,
        currentStateVer,
        currentIndexVer,
      });
    });
  });

  // 同步外部 ignoreWhitespace 开关到控制器
  $effect(() => {
    const current = activeController;
    const nextIw = ignoreWhitespace;
    const iwControlled = isIgnoreWhitespaceControlled;

    untrack(() => {
      syncCommitDetailsIgnoreWhitespaceProp({
        current,
        state: propSyncState,
        nextIw,
        iwControlled,
        onSetLocalIgnoreWhitespace: (value) => {
          localIgnoreWhitespace = value;
        },
      });
    });
  });

  const controllerState = $derived.by<CommitDetailsState | null>(() => {
    void controllerVersion;
    return activeController !== null ? activeController.getState() : null;
  });

  const activeDetail = $derived<CommitDetailResponse | null>(
    detail !== undefined ? detail : (controllerState?.detail ?? null),
  );

  const activeDiff = $derived<DiffResponse | null>(
    diff !== undefined ? diff : (controllerState?.activeDiff ?? null),
  );

  const isDetailLoading = $derived<boolean>(controllerState?.detailLoading ?? false);
  const detailError = $derived<CommandError | null>(controllerState?.detailError ?? null);
  const isDiffLoading = $derived<boolean>(controllerState?.diffLoading ?? false);
  const diffError = $derived<CommandError | null>(controllerState?.diffError ?? null);

  const activeSelectedParentOid = $derived<string | null>(
    resolveCommitDetailsSelectedParentOid(activeDetail, controllerState),
  );

  const activeSelectedFilePath = $derived<string | null>(
    resolveCommitDetailsSelectedFilePath({
      controllerState,
      activeDetail,
      localSelectedFilePath,
    }),
  );

  const activeSelectedFile = $derived<CommitFileEntry | null>(
    activeDetail !== null && activeSelectedFilePath !== null
      ? (activeDetail.files.find((file) => file.repoPath === activeSelectedFilePath) ?? null)
      : null,
  );

  const activeCommitIdentityKey = $derived<string>(
    `${activeDetail?.repoId ?? controllerState?.repoId ?? repoId ?? ''}|${activeDetail?.commitOid ?? controllerState?.commitOid ?? commitOid ?? ''}`,
  );

  const activeParentIdentityKey = $derived<string>(
    `${activeCommitIdentityKey}|${activeSelectedParentOid ?? ''}`,
  );

  // 切换提交时彻底重置复制反馈、长正文展开态、文件展开态与大 Diff 解锁态，杜绝旧提交状态残留
  $effect(() => {
    const _commitKey = activeCommitIdentityKey;
    void _commitKey;
    untrack(() => {
      clearCopyFeedbackState();
      isBodyExpanded = false;
      isSelectedFileExpanded = true;
      releasedCollapsedImageDiff = null;
      localSelectedFilePath = null;
      if (revealedLargeDiffKeys.size > 0) {
        revealedLargeDiffKeys = new Set();
      }
    });
  });

  // 切换合并提交父节点时重置文件展开态与大 Diff 解锁态，避免沿用旧父节点的展开/折叠视图态
  $effect(() => {
    const _parentKey = activeParentIdentityKey;
    void _parentKey;
    untrack(() => {
      isSelectedFileExpanded = true;
      releasedCollapsedImageDiff = null;
      if (revealedLargeDiffKeys.size > 0) {
        revealedLargeDiffKeys = new Set();
      }
    });
  });

  // 收起图片文件时其预览租约句柄已随 ImageDiff 卸载释放，重新展开前阻断旧死句柄传入子视图
  const paneActiveDiff = $derived<DiffResponse | null>(
    diff === undefined &&
      activeDiff !== null &&
      activeDiff === releasedCollapsedImageDiff
      ? null
      : activeDiff,
  );

  const visibleCopyFeedback = $derived<CommitShaCopyFeedback>(
    resolveVisibleShaCopyFeedback(copyFeedback, activeDetail?.commitOid ?? null),
  );

  const largeDiffSummary = $derived<LargeDiffSummaryEvaluation>(
    evaluateLargeDiffSummary(paneActiveDiff, controllerState?.expandedChunks),
  );

  const isLargeDiffRevealed = $derived<boolean>(
    largeDiffSummary.diffKey.length > 0 &&
      revealedLargeDiffKeys.has(largeDiffSummary.diffKey),
  );

  const isExpandingNextChunk = $derived<boolean>(
    largeDiffSummary.nextUnloadedSlice !== null &&
      (controllerState?.expandingChunkKeys.has(
        makeChunkKey(
          largeDiffSummary.nextUnloadedSlice.hunkIndex,
          largeDiffSummary.nextUnloadedSlice.chunkIndex,
        ),
      ) ??
        false),
  );

  // 与控制器共享去重释放表，避免控制器与内置 DiffViewer 重复释放同一图片预览句柄
  const coordinatedReleasePreview: ImagePreviewReleaser = (
    previewHandle: string,
    ctx?: { repoId?: string },
  ): Promise<void> => {
    const ctrl = untrack(() => activeController);
    if (ctrl !== null) {
      return ctrl.releasePreviewHandle(previewHandle, ctx);
    }
    const externalReleaser = untrack(() => releasePreview);
    if (externalReleaser) {
      return Promise.resolve(externalReleaser(previewHandle, ctx));
    }
    return defaultReleaseCommitPreview(previewHandle, ctx);
  };

  const activeViewMode = $derived<DiffViewMode>(
    resolveCommitDetailsViewMode({
      isControlled: isViewModeControlled,
      viewMode,
      localViewMode,
    }),
  );

  const activeIgnoreWhitespace = $derived<boolean>(
    resolveCommitDetailsIgnoreWhitespace({
      isControlled: isIgnoreWhitespaceControlled,
      ignoreWhitespace,
      controllerState,
      localIgnoreWhitespace,
    }),
  );

  const EMPTY_HIGHLIGHTED_LINES: ReadonlyMap<string, readonly HighlightedToken[]> = new Map();

  // 将 CommitDetailsController 桥接为轻量 DiffViewerController，把增量展开分片态透传给内置 UnifiedDiff（R1-P1-14）
  const diffViewerBridge = $derived.by<DiffViewerController | undefined>(() => {
    const ctrl = activeController;
    const hasExternalDiffProp = diff !== undefined;
    if (ctrl === null || hasExternalDiffProp) {
      return undefined;
    }
    return createCommitDetailsDiffViewerBridge({
      controller: ctrl,
      getActiveViewMode: () => activeViewMode,
      getTheme: () => theme,
      emptyHighlightedLines: EMPTY_HIGHLIGHTED_LINES,
    });
  });

  const resolvedParents = $derived<CommitParentSummary[]>(
    activeDetail !== null
      ? resolveCommitParents(activeDetail)
      : (controllerState?.availableParents ?? []),
  );

  const parentMode = $derived<CommitParentMode>(
    activeDetail !== null ? getCommitParentMode(activeDetail) : 'root',
  );

  const detailBadges = $derived(
    activeDetail !== null
      ? parseCommitRefBadges(activeDetail.refBadges, { refs })
      : [],
  );

  const hasDistinctCommitter = $derived<boolean>(
    hasDistinctCommitCommitter(activeDetail),
  );

  // 将当前提交详情摘要同步到 focusStore，支持 commit_list 作用域下 edit.copy
  $effect(() => {
    const targetFocus = focus;
    const currentDetail = activeDetail;
    if (!targetFocus) {
      return;
    }
    untrack(() => {
      targetFocus.setSelectedCommitDetailsText(
        currentDetail !== null ? formatCommitCopySummary(currentDetail) : '',
      );
    });
  });

  function handleSelectParent(nextParentOid: string): void {
    onParentChange?.(nextParentOid);
    if (activeController !== null) {
      void activeController.selectParent(nextParentOid);
    }
  }

  function collapseSelectedFileDiff(): void {
    if (
      activeController !== null &&
      diff === undefined &&
      activeDiff !== null &&
      activeDiff.kind === 'Image'
    ) {
      releasedCollapsedImageDiff = activeDiff;
    }
    isSelectedFileExpanded = false;
  }

  /**
   * 展开当前已选文件差异：
   * 非外部受控且当前为图片文件时，因收起卸载已释放旧 previewHandle，须先拦截旧 diff 并调用 reloadDiff 重新签发句柄。
   */
  function expandSelectedFileDiff(repoPath: string): void {
    const canReloadViaController = activeController !== null && diff === undefined;
    const isStaleImageDiff =
      canReloadViaController &&
      activeDiff !== null &&
      activeDiff.kind === 'Image' &&
      activeDiff.repoPath === repoPath;

    if (isStaleImageDiff && activeController !== null) {
      releasedCollapsedImageDiff = activeDiff;
      isSelectedFileExpanded = true;
      if (controllerState?.selectedFilePath === repoPath) {
        void activeController.reloadDiff();
      } else {
        void activeController.selectFile(repoPath);
      }
      return;
    }

    isSelectedFileExpanded = true;
    if (
      canReloadViaController &&
      activeController !== null &&
      activeDiff === null &&
      !isDiffLoading
    ) {
      if (controllerState?.selectedFilePath === repoPath) {
        void activeController.reloadDiff();
      } else {
        void activeController.selectFile(repoPath);
      }
    }
  }

  function applySelectAndExpandFile(file: CommitFileEntry): void {
    if (activeSelectedFilePath === file.repoPath) {
      if (!isSelectedFileExpanded) {
        expandSelectedFileDiff(file.repoPath);
      }
      return;
    }
    releasedCollapsedImageDiff = null;
    isSelectedFileExpanded = true;
    onSelectFile?.(file);
    if (activeController !== null) {
      void activeController.selectFile(file.repoPath);
    } else {
      localSelectedFilePath = file.repoPath;
    }
  }

  function handleSelectFile(file: CommitFileEntry): void {
    const nextState = transitionCommitFileExpandOnClick(
      {
        selectedFilePath: activeSelectedFilePath,
        isExpanded: isSelectedFileExpanded,
      },
      file.repoPath,
    );
    if (activeSelectedFilePath === file.repoPath) {
      if (nextState.isExpanded) {
        expandSelectedFileDiff(file.repoPath);
      } else {
        collapseSelectedFileDiff();
      }
      return;
    }
    releasedCollapsedImageDiff = null;
    isSelectedFileExpanded = true;
    onSelectFile?.(file);
    if (activeController !== null) {
      void activeController.selectFile(file.repoPath);
    } else {
      localSelectedFilePath = file.repoPath;
    }
  }

  function handleToggleSelectedFileExpand(): void {
    if (activeSelectedFile === null) {
      return;
    }
    if (isSelectedFileExpanded) {
      collapseSelectedFileDiff();
    } else {
      expandSelectedFileDiff(activeSelectedFile.repoPath);
    }
  }

  function handleExpandSelectedFile(): void {
    if (activeSelectedFile === null) {
      return;
    }
    expandSelectedFileDiff(activeSelectedFile.repoPath);
  }

  function handleFileListKeyDown(event: KeyboardEvent): void {
    if (activeDetail === null) {
      return;
    }
    const action = resolveCommitFileListKeyAction(
      activeDetail.files,
      activeSelectedFilePath,
      event,
    );
    if (action.type === 'none') {
      return;
    }
    event.preventDefault();
    if (action.type === 'select') {
      applySelectAndExpandFile(action.file);
    } else {
      handleSelectFile(action.file);
    }
  }

  function handleRevealLargeDiff(): void {
    if (largeDiffSummary.diffKey.length === 0) {
      return;
    }
    const next = new Set(revealedLargeDiffKeys);
    next.add(largeDiffSummary.diffKey);
    revealedLargeDiffKeys = next;
  }

  function handleCollapseLargeDiff(): void {
    if (largeDiffSummary.diffKey.length === 0) {
      return;
    }
    const next = new Set(revealedLargeDiffKeys);
    next.delete(largeDiffSummary.diffKey);
    revealedLargeDiffKeys = next;
  }

  function handleToggleBodyExpand(): void {
    isBodyExpanded = !isBodyExpanded;
  }

  function handleViewModeChange(nextMode: DiffViewMode): void {
    onViewModeChange?.(nextMode);
    if (!isViewModeControlled) {
      localViewMode = nextMode;
    }
  }

  function handleIgnoreWhitespaceChange(nextValue: boolean): void {
    onIgnoreWhitespaceChange?.(nextValue);
    if (isIgnoreWhitespaceControlled) {
      return;
    }
    if (activeController !== null) {
      void activeController.setIgnoreWhitespace(nextValue);
    } else {
      localIgnoreWhitespace = nextValue;
    }
  }

  async function handleExpandChunk(slice: DiffChunkSlice): Promise<void> {
    if (activeController !== null) {
      await activeController.expandChunk(slice);
    }
  }

  function scheduleCopyFeedbackReset(
    expectedSha: string,
    expectedSeq: number,
    delayMs: number,
  ): void {
    if (copyResetTimer !== null) {
      clearTimeout(copyResetTimer);
    }
    copyResetTimer = setTimeout(() => {
      copyResetTimer = null;
      if (
        componentAlive &&
        expectedSeq === copySeq &&
        copyFeedback.sha !== null &&
        normalizeCommitOid(copyFeedback.sha) === normalizeCommitOid(expectedSha)
      ) {
        copyFeedback = createIdleShaCopyFeedback();
      }
    }, delayMs);
  }

  async function handleCopySha(): Promise<void> {
    if (activeDetail === null) {
      return;
    }
    const sha = activeDetail.commitOid;
    copySeq += 1;
    const capturedSeq = copySeq;
    try {
      if (copyText) {
        await copyText(sha);
      } else if (
        typeof navigator !== 'undefined' &&
        navigator.clipboard &&
        typeof navigator.clipboard.writeText === 'function'
      ) {
        await navigator.clipboard.writeText(sha);
      } else {
        throw new Error('剪贴板接口不可用');
      }

      // 异步复制完成前若已卸载、被新复制/切提交作废，或切换至另一提交，严禁回填旧结果
      if (
        !componentAlive ||
        capturedSeq !== copySeq ||
        activeDetail === null ||
        normalizeCommitOid(activeDetail.commitOid) !== normalizeCommitOid(sha)
      ) {
        return;
      }

      copyFeedback = createCopiedShaFeedback(sha);
      onCopySha?.(sha);
      scheduleCopyFeedbackReset(sha, capturedSeq, 1500);
    } catch {
      if (
        !componentAlive ||
        capturedSeq !== copySeq ||
        activeDetail === null ||
        normalizeCommitOid(activeDetail.commitOid) !== normalizeCommitOid(sha)
      ) {
        return;
      }
      copyFeedback = createFailedShaCopyFeedback(sha);
      scheduleCopyFeedbackReset(sha, capturedSeq, 2500);
    }
  }

  function handleRetryDetail(): void {
    if (activeController !== null) {
      void activeController.reloadDetail();
    }
  }

  function handleRetryDiff(): void {
    if (activeController !== null) {
      void activeController.reloadDiff();
    }
  }
</script>

<section
  class="commit-details-root"
  data-testid="commit-details-root"
  data-focus-scope="diff_viewer"
  data-repo-id={activeDetail?.repoId ?? controllerState?.repoId ?? repoId ?? ''}
  data-commit-oid={activeDetail?.commitOid ?? controllerState?.commitOid ?? commitOid ?? ''}
  data-selected-parent-oid={activeSelectedParentOid ?? ''}
  data-parent-mode={activeDetail !== null ? parentMode : 'none'}
  aria-label="提交详情与变更检视器"
>
  {#if isDetailLoading && activeDetail === null}
    <CommitDetailsStatePanels
      kind="loading"
      {resolvedParents}
      onSelectParent={handleSelectParent}
    />
  {:else if detailError !== null && activeDetail === null}
    <CommitDetailsStatePanels
      kind="error"
      {resolvedParents}
      {detailError}
      hasController={activeController !== null}
      onSelectParent={handleSelectParent}
      onRetryDetail={handleRetryDetail}
    />
  {:else if activeDetail === null}
    <CommitDetailsStatePanels kind="empty" />
  {:else}
    <!-- 提交头信息：身份与引用 → 完整说明 → 父节点对比基准 -->
    <CommitDetailsHeader
      {activeDetail}
      copyFeedback={visibleCopyFeedback}
      {detailBadges}
      {hasDistinctCommitter}
      {parentMode}
      {resolvedParents}
      {activeSelectedParentOid}
      {isBodyExpanded}
      {isDetailLoading}
      {detailError}
      {activeController}
      {handleSelectParent}
      {handleCopySha}
      {handleToggleBodyExpand}
      {handleRetryDetail}
    />

    <!-- 提交变更文件列表与按需展开 Diff 主体区 -->
    <div class="commit-content-split">
      <CommitDetailsFilesPane
        {activeDetail}
        {activeDiff}
        {activeSelectedFilePath}
        {isSelectedFileExpanded}
        {handleFileListKeyDown}
        {handleSelectFile}
        {handleToggleSelectedFileExpand}
      />

      <CommitDetailsDiffPane
        selectedFile={activeSelectedFile}
        {isSelectedFileExpanded}
        {isDiffLoading}
        activeDiff={paneActiveDiff}
        {diffError}
        {largeDiffSummary}
        {isLargeDiffRevealed}
        {isExpandingNextChunk}
        {activeController}
        {diffViewerBridge}
        {activeViewMode}
        {activeIgnoreWhitespace}
        {theme}
        {handleViewModeChange}
        {handleIgnoreWhitespaceChange}
        {handleExpandChunk}
        {handleRetryDiff}
        onExpandSelectedFile={handleExpandSelectedFile}
        onRevealLargeDiff={handleRevealLargeDiff}
        onCollapseLargeDiff={handleCollapseLargeDiff}
        {resolvePreview}
        {coordinatedReleasePreview}
        {previewSources}
        {imageSlot}
        {metadataSlot}
        {binarySlot}
        {splitSlot}
      />
    </div>
  {/if}
</section>

<style>
  .commit-details-root {
    display: flex;
    flex-direction: column;
    height: 100%;
    min-height: 0;
    min-width: 0;
    background: var(--bg-panel);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-sm);
    line-height: var(--line-height-base);
    user-select: none;
    -webkit-user-select: none;
    overflow: hidden;
  }

  .commit-content-split {
    display: flex;
    flex-direction: column;
    flex: 1;
    min-height: 0;
    min-width: 0;
    overflow: hidden;
  }
</style>
