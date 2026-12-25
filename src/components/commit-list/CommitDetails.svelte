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
</script>

<script lang="ts">
  // 提交详情检视器组件：展示作者/提交者、完整 SHA（含复制）、完整说明、ref 徽标、Parent 切换与变更文件 Diff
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
  import { defaultReleaseCommitPreview } from './commit-details-diff';
  import { createCommitDetailsController } from './commit-details-controller';
  import { createCommitDetailsDiffViewerBridge } from './commit-details-bridge';
  import {
    createCommitDetailsPropSyncState,
    syncCommitDetailsIgnoreWhitespaceProp,
    syncCommitDetailsTargetProps,
  } from './commit-details-sync';
  import {
    hasDistinctCommitCommitter,
    resolveCommitDetailsIgnoreWhitespace,
    resolveCommitDetailsSelectedFilePath,
    resolveCommitDetailsSelectedParentOid,
    resolveCommitDetailsViewMode,
    resolveCommitFileListKeyboardTarget,
  } from './commit-details-view-model';
  import { parseCommitRefBadges } from './commit-list-refs';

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
  let copiedSha = $state<string | null>(null);
  let copyResetTimer: ReturnType<typeof setTimeout> | null = null;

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

  onDestroy(() => {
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

  function handleSelectFile(file: CommitFileEntry): void {
    onSelectFile?.(file);
    if (activeController !== null) {
      void activeController.selectFile(file.repoPath);
    } else {
      localSelectedFilePath = file.repoPath;
    }
  }

  function handleFileListKeyDown(event: KeyboardEvent): void {
    if (activeDetail === null) {
      return;
    }
    const targetFile = resolveCommitFileListKeyboardTarget(
      activeDetail.files,
      activeSelectedFilePath,
      event,
    );
    if (targetFile !== null) {
      event.preventDefault();
      handleSelectFile(targetFile);
    }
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

  async function handleCopySha(): Promise<void> {
    if (activeDetail === null) {
      return;
    }
    const sha = activeDetail.commitOid;
    try {
      if (copyText) {
        await copyText(sha);
      } else if (
        typeof navigator !== 'undefined' &&
        navigator.clipboard &&
        typeof navigator.clipboard.writeText === 'function'
      ) {
        await navigator.clipboard.writeText(sha);
      }
      copiedSha = sha;
      onCopySha?.(sha);
      if (copyResetTimer !== null) {
        clearTimeout(copyResetTimer);
      }
      copyResetTimer = setTimeout(() => {
        copiedSha = null;
        copyResetTimer = null;
      }, 1500);
    } catch {
      // 剪贴板权限受限时静默降级，不中断详情查看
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
    <!-- 提交头信息：完整 SHA、复制按钮、ref 徽标、完整提交说明、作者/提交者与 Parent 选择器 -->
    <CommitDetailsHeader
      {activeDetail}
      {copiedSha}
      {detailBadges}
      {hasDistinctCommitter}
      {parentMode}
      {resolvedParents}
      {activeSelectedParentOid}
      {isDetailLoading}
      {detailError}
      {activeController}
      {handleSelectParent}
      {handleCopySha}
      {handleRetryDetail}
    />

    <!-- 提交变更文件列表与所选文件 Diff 主体区 -->
    <div class="commit-content-split">
      <CommitDetailsFilesPane
        {activeDetail}
        {activeSelectedFilePath}
        {handleFileListKeyDown}
        {handleSelectFile}
      />

      <CommitDetailsDiffPane
        {isDiffLoading}
        {activeDiff}
        {diffError}
        {activeController}
        {diffViewerBridge}
        {activeViewMode}
        {activeIgnoreWhitespace}
        {theme}
        {handleViewModeChange}
        {handleIgnoreWhitespaceChange}
        {handleExpandChunk}
        {handleRetryDiff}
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
  }

  .commit-content-split {
    display: flex;
    flex-direction: column;
    flex: 1;
    min-height: 0;
    overflow: hidden;
  }
</style>
