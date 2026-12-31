<script module lang="ts">
  // 纯逻辑已按职责拆分至同级 .ts 模块，此处保留原具名导出与模块作用域绑定
  import * as __mod_unifiedDiffFormat from './unifiedDiffFormat';
  import type {
    UnifiedDiffHunkHeaderRow,
    UnifiedDiffCodeLineRow,
    UnifiedDiffChunkExpandRow,
    UnifiedDiffRow,
    BuildUnifiedDiffRowsOptions,
    VirtualWindowOptions,
    VirtualWindowItem,
    VirtualWindowSlice,
    DiffScrollAnchor,
    HighlightedLinesSource,
  } from './unifiedDiffFormat';
  import * as __mod_unifiedDiffRows from './unifiedDiffRows';
  import type { CommandError, DiffBasis, DiffChunkSlice, DiffLine, DiffResponse } from '$lib/ipc';
  export const DEFAULT_DIFF_ROW_HEIGHT = __mod_unifiedDiffFormat.DEFAULT_DIFF_ROW_HEIGHT;
  export const DEFAULT_DIFF_VIEWPORT_HEIGHT = __mod_unifiedDiffFormat.DEFAULT_DIFF_VIEWPORT_HEIGHT;
  export const DEFAULT_DIFF_OVERSCAN = __mod_unifiedDiffFormat.DEFAULT_DIFF_OVERSCAN;
  export const makeChunkKey = __mod_unifiedDiffFormat.makeChunkKey;
  export const makeDiffLineKey = __mod_unifiedDiffFormat.makeDiffLineKey;
  export const formatTruncatedReasonLabel = __mod_unifiedDiffFormat.formatTruncatedReasonLabel;
  export const formatByteSize = __mod_unifiedDiffFormat.formatByteSize;
  export const getDiffLinePrefix = __mod_unifiedDiffFormat.getDiffLinePrefix;
  export const formatHunkRangeHeader = __mod_unifiedDiffFormat.formatHunkRangeHeader;
  export const formatTokenStyle = __mod_unifiedDiffFormat.formatTokenStyle;
  export const lookupHighlightedTokens = __mod_unifiedDiffFormat.lookupHighlightedTokens;
  export const buildUnifiedDiffRows = __mod_unifiedDiffRows.buildUnifiedDiffRows;
  export const computeVirtualWindow = __mod_unifiedDiffRows.computeVirtualWindow;
  export const captureUnifiedScrollAnchor = __mod_unifiedDiffRows.captureUnifiedScrollAnchor;
  export const resolveUnifiedScrollTopForAnchor =
    __mod_unifiedDiffRows.resolveUnifiedScrollTopForAnchor;
  export type {
    UnifiedDiffHunkHeaderRow,
    UnifiedDiffCodeLineRow,
    UnifiedDiffChunkExpandRow,
    UnifiedDiffRow,
    BuildUnifiedDiffRowsOptions,
    VirtualWindowOptions,
    VirtualWindowItem,
    VirtualWindowSlice,
    DiffScrollAnchor,
    HighlightedLinesSource,
  };
</script>

<script lang="ts">
  // Unified Diff 虚拟化渲染组件：支持等高虚拟滚动、Hunk 头、旧/新双行号、语法高亮 Token、大体积摘要与按块展开
  import { onDestroy, untrack } from 'svelte';
  import {
    createVirtualizer,
    type SvelteVirtualizer,
    type VirtualItem,
  } from '@tanstack/svelte-virtual';
  import {
    buildEmptyDiffBasisGuidance,
    type DiffBasisAvailability,
    type EmptyDiffBasisGuidance,
  } from './diffBasisModel';
  import {
    applyProgrammaticScrollTop,
    consumeProgrammaticScrollEcho,
    createProgrammaticScrollGuard,
    resetProgrammaticScrollGuard,
  } from './unifiedDiffFormat';
  import type { HunkAction } from '$lib/ipc';
  import type { HunkHeaderTarget } from './hunkActionsModel';
  import HunkActions from './HunkActions.svelte';

  interface UnifiedDiffProps {
    /** 当前渲染的文本 Diff 响应 */
    diff: DiffResponse;
    /** 按 lineKey 映射的 Shiki 高亮 Token 集合 */
    highlightedLines?: HighlightedLinesSource;
    /** 摘要模式下已按需加载的分片行表（key 为 `${hunkIndex}:${chunkIndex}`） */
    expandedChunks?: ReadonlyMap<string, readonly DiffLine[]>;
    /** 当前正在加载中的分片键集合 */
    expandingChunkKeys?: ReadonlySet<string>;
    /** 按分片键记录的展开失败错误表 */
    chunkErrors?: ReadonlyMap<string, CommandError>;
    /** 点击展开单个 Hunk/Chunk 分片回调 */
    onExpandChunk?: (slice: DiffChunkSlice) => void | Promise<void>;
    /** 当前选中文件在 Staged / Unstaged 双侧的存在性（用于精准空态指引） */
    basisAvailability?: DiffBasisAvailability;
    /** 空态下推荐切换到另一对比基准的回调 */
    onSwitchBasis?: (nextBasis: DiffBasis) => void;
    /** 滚动容器高度（逻辑像素，缺省使用默认值或实测高度） */
    viewportHeight?: number;
    /** 单行固定高度（逻辑像素） */
    rowHeight?: number;
    /** 视口上下预渲染缓冲区行数 */
    overscan?: number;
    /** 初始滚动位置（逻辑像素，便于视口跳转测试与恢复） */
    initialScrollTop?: number;
    /** 来自 Unified ↔ Split 视图切换的逻辑滚动锚点（存在时优先于 initialScrollTop 还原位置） */
    scrollAnchor?: DiffScrollAnchor | null;
    /** 用户在 Unified 视图主动滚动时上报的最新逻辑行锚点 */
    onScrollAnchorChange?: (anchor: DiffScrollAnchor | null) => void;
    /** 是否正在后台执行 Shiki 语法高亮 */
    highlightPending?: boolean;
    /** 当前识别的高亮语言名称 */
    highlightLanguage?: string;
    /** 当前是否启用忽略空白显示模式 */
    ignoreWhitespace?: boolean;
    /** 是否在 Hunk 头部渲染局部写入按钮（仅工作副本可写上下文开启） */
    hunkActionsEnabled?: boolean;
    /** 当前是否处于 Hunk 写入或仓库忙碌态 */
    hunkActionBusy?: boolean;
    /** 当前正在执行的 Hunk 键（`${hunkIndex}:${action}`） */
    pendingHunkKey?: string | null;
    /** 当前文件真实允许执行的 Hunk 动作列表（如未跟踪文件仅允许 Stage） */
    hunkAllowedActions?: readonly HunkAction[];
    /** 未跟踪文件改用文件右键移入废纸篓的中文引导提示 */
    hunkUntrackedDiscardHint?: string | null;
    /** 可选额外禁用原因（如写后待恢复阻断） */
    hunkDisabledReason?: string | null;
    /** 当前展示 Diff 绑定的完整身份键（含仓库代次、文件代次、路径、指纹与双版本，用于重挂载与旧监听作废，R2-P1-01） */
    hunkIdentityKey?: string;
    /** 触发 Hunk 局部写入回调 */
    onRequestHunkAction?: (target: HunkHeaderTarget, action: HunkAction) => void;
  }

  let {
    diff,
    highlightedLines,
    expandedChunks,
    expandingChunkKeys,
    chunkErrors,
    onExpandChunk,
    basisAvailability = {
      hasStaged: false,
      hasUnstaged: false,
      isConflicted: false,
      isPartiallyStaged: false,
    },
    onSwitchBasis,
    viewportHeight = DEFAULT_DIFF_VIEWPORT_HEIGHT,
    rowHeight = DEFAULT_DIFF_ROW_HEIGHT,
    overscan = DEFAULT_DIFF_OVERSCAN,
    initialScrollTop = 0,
    scrollAnchor = null,
    onScrollAnchorChange,
    highlightPending = false,
    highlightLanguage,
    ignoreWhitespace = false,
    hunkActionsEnabled = false,
    hunkActionBusy = false,
    pendingHunkKey = null,
    hunkAllowedActions = undefined,
    hunkUntrackedDiscardHint = null,
    hunkDisabledReason = null,
    hunkIdentityKey = undefined,
    onRequestHunkAction,
  }: UnifiedDiffProps = $props();

  let componentAlive = true;
  let liveHunkIdentityKey = '';
  onDestroy(() => {
    componentAlive = false;
    liveHunkIdentityKey = '';
  });

  let scrollContainerEl = $state<HTMLDivElement | null>(null);
  let userScrollTop = $state<number | null>(null);
  let tanstackItems = $state<readonly VirtualItem[] | null>(null);
  let tanstackTotalSize = $state<number | null>(null);
  let virtualizerReady = $state<boolean>(false);
  let virtualizerRef: SvelteVirtualizer<HTMLDivElement, HTMLDivElement> | null = null;
  let lastDiffIdentity = '';
  const programmaticScrollGuard = createProgrammaticScrollGuard();

  const safeRowHeight = $derived<number>(
    Number.isFinite(rowHeight) && rowHeight > 0 ? rowHeight : DEFAULT_DIFF_ROW_HEIGHT,
  );
  const safeViewportHeight = $derived<number>(
    Number.isFinite(viewportHeight) && viewportHeight > 0
      ? viewportHeight
      : DEFAULT_DIFF_VIEWPORT_HEIGHT,
  );
  const safeOverscan = $derived<number>(
    Number.isFinite(overscan) && overscan >= 0 ? Math.floor(overscan) : DEFAULT_DIFF_OVERSCAN,
  );

  const allRows = $derived<UnifiedDiffRow[]>(
    buildUnifiedDiffRows(diff, {
      expandedChunks,
      expandingChunkKeys,
      chunkErrors,
    }),
  );

  const resolvedInitialScrollTop = $derived.by<number>(() => {
    const anchorTop = resolveUnifiedScrollTopForAnchor(allRows, scrollAnchor, safeRowHeight);
    if (anchorTop !== null) {
      return anchorTop;
    }
    return Number.isFinite(initialScrollTop) && initialScrollTop > 0 ? initialScrollTop : 0;
  });

  const effectiveScrollTop = $derived<number>(userScrollTop ?? resolvedInitialScrollTop);

  const fallbackWindow = $derived<VirtualWindowSlice<UnifiedDiffRow>>(
    computeVirtualWindow(allRows, {
      scrollTop: effectiveScrollTop,
      viewportHeight: safeViewportHeight,
      rowHeight: safeRowHeight,
      overscan: safeOverscan,
    }),
  );

  const renderedItems = $derived.by<VirtualWindowItem<UnifiedDiffRow>[]>(() => {
    if (tanstackItems !== null && tanstackItems.length > 0) {
      const mapped: VirtualWindowItem<UnifiedDiffRow>[] = [];
      for (const vItem of tanstackItems) {
        const row = allRows[vItem.index];
        if (row !== undefined) {
          mapped.push({
            index: vItem.index,
            top: vItem.start,
            size: vItem.size,
            row,
          });
        }
      }
      if (mapped.length > 0) {
        return mapped;
      }
    }
    return fallbackWindow.items;
  });

  const totalHeight = $derived<number>(
    tanstackTotalSize !== null && tanstackItems !== null && tanstackItems.length > 0
      ? tanstackTotalSize
      : fallbackWindow.totalHeight,
  );

  const renderedStartIndex = $derived<number>(
    renderedItems.length > 0 ? renderedItems[0].index : 0,
  );
  const renderedEndIndex = $derived<number>(
    renderedItems.length > 0 ? renderedItems[renderedItems.length - 1].index : -1,
  );

  const loadedChunkCount = $derived.by<number>(() => {
    if (!diff.summaryOnly) {
      return diff.chunks.length;
    }
    let count = 0;
    for (const slice of diff.chunks) {
      if (expandedChunks?.has(makeChunkKey(slice.hunkIndex, slice.chunkIndex))) {
        count += 1;
      }
    }
    return count;
  });

  const showSummaryBanner = $derived<boolean>(
    diff.summaryOnly || diff.truncatedReasons.length > 0,
  );

  const effectiveIgnoreWhitespace = $derived<boolean>(
    diff.ignoreWhitespace || ignoreWhitespace,
  );

  const emptyBasisGuidance = $derived<EmptyDiffBasisGuidance>(
    buildEmptyDiffBasisGuidance(diff.basis, basisAvailability),
  );

  // 切换文件/基准/源指纹时重置滚动偏移，避免新文件沿用旧文件的深处滚位
  $effect(() => {
    const nextIdentity = `${diff.repoId}|${diff.commitOid ?? ''}|${diff.parentOid ?? ''}|${diff.repoPath}|${diff.basis}|${diff.ignoreWhitespace ? 'iw1' : 'iw0'}|${diff.sourceFingerprint}`;
    if (lastDiffIdentity !== '' && lastDiffIdentity !== nextIdentity) {
      userScrollTop = null;
      resetProgrammaticScrollGuard(programmaticScrollGuard);
      const targetTop = untrack(() => resolvedInitialScrollTop);
      if (scrollContainerEl !== null) {
        applyProgrammaticScrollTop(programmaticScrollGuard, scrollContainerEl, targetTop);
      }
    }
    lastDiffIdentity = nextIdentity;
  });

  // 挂载或未主动滚动期间同步还原来自 Split ↔ Unified 的逻辑锚点滚动偏移（读取实际接受值过滤夹紧回声）
  $effect(() => {
    const hostEl = scrollContainerEl;
    if (hostEl === null || userScrollTop !== null) {
      return;
    }
    const targetTop = resolvedInitialScrollTop;
    applyProgrammaticScrollTop(programmaticScrollGuard, hostEl, targetTop);
  });

  // 浏览器运行时挂载 @tanstack/svelte-virtual 驱动真实容器虚拟化，卸载时自动清理订阅
  $effect(() => {
    if (typeof window === 'undefined' || scrollContainerEl === null) {
      virtualizerRef = null;
      virtualizerReady = false;
      tanstackItems = null;
      tanstackTotalSize = null;
      return;
    }

    const hostEl = scrollContainerEl;
    const initCount = untrack(() => allRows.length);
    const initSize = untrack(() => safeRowHeight);
    const initScan = untrack(() => safeOverscan);
    const initHeight = untrack(() => safeViewportHeight);
    const initOffset = untrack(() => effectiveScrollTop);

    const virtualizerStore = createVirtualizer<HTMLDivElement, HTMLDivElement>({
      count: initCount,
      getScrollElement: () => hostEl,
      estimateSize: () => initSize,
      overscan: initScan,
      initialRect: { width: 800, height: initHeight },
      initialOffset: initOffset,
    });

    const unsubscribe = virtualizerStore.subscribe(
      (instance: SvelteVirtualizer<HTMLDivElement, HTMLDivElement>) => {
        virtualizerRef = instance;
        virtualizerReady = true;
        tanstackItems = instance.getVirtualItems();
        tanstackTotalSize = instance.getTotalSize();
      },
    );

    return () => {
      unsubscribe();
      virtualizerRef = null;
      virtualizerReady = false;
      tanstackItems = null;
      tanstackTotalSize = null;
    };
  });

  // 行数或行高/视口尺寸变更时增量更新虚拟化器参数，不重建滚动实例
  $effect(() => {
    if (!virtualizerReady) {
      return;
    }
    const count = allRows.length;
    const estSize = safeRowHeight;
    const scan = safeOverscan;
    const vpHeight = safeViewportHeight;
    untrack(() => {
      virtualizerRef?.setOptions({
        count,
        estimateSize: () => estSize,
        overscan: scan,
        initialRect: { width: 800, height: vpHeight },
      });
    });
  });

  function handleViewportScroll(event: UIEvent & { currentTarget: HTMLDivElement }): void {
    const nextTop = event.currentTarget.scrollTop;
    if (consumeProgrammaticScrollEcho(programmaticScrollGuard, nextTop)) {
      return;
    }
    userScrollTop = nextTop;
    onScrollAnchorChange?.(captureUnifiedScrollAnchor(allRows, nextTop, safeRowHeight));
  }

  function triggerExpandChunk(slice: DiffChunkSlice): void {
    if (!onExpandChunk) {
      return;
    }
    void onExpandChunk(slice);
  }

  function resolvePendingActionForHunk(hunkIndex: number): HunkAction | null {
    if (pendingHunkKey === null) {
      return null;
    }
    if (pendingHunkKey === `${hunkIndex}:Stage`) {
      return 'Stage';
    }
    if (pendingHunkKey === `${hunkIndex}:Unstage`) {
      return 'Unstage';
    }
    if (pendingHunkKey === `${hunkIndex}:Discard`) {
      return 'Discard';
    }
    return null;
  }

  const effectiveHunkIdentityKey = $derived<string>(
    hunkIdentityKey !== undefined && hunkIdentityKey.length > 0
      ? hunkIdentityKey
      : `${diff.repoId}|${diff.repoPath}|${diff.basis}|${effectiveIgnoreWhitespace ? 'iw1' : 'iw0'}|${diff.sourceFingerprint}|${diff.stateVersion}|${diff.indexVersion}`,
  );

  $effect.pre(() => {
    liveHunkIdentityKey = effectiveHunkIdentityKey;
  });

  /**
   * 为单个 Hunk 头部创建冻结完整 Diff 身份快照的触发回调（R2-P1-01）：
   * - 创建时即冻结 repoId/repoPath/basis/sourceFingerprint/双版本与回调引用；
   * - 执行时严禁重读当前最新 diff 去拼装请求，仅比对冻结身份与实时身份是否完全一致。
   */
  function createFrozenHunkTrigger(
    row: UnifiedDiffHunkHeaderRow,
    capturedDiff: DiffResponse,
    capturedHandler: ((target: HunkHeaderTarget, action: HunkAction) => void) | undefined,
    capturedIdentityKey: string,
  ): (action: HunkAction) => void {
    const frozenTarget: HunkHeaderTarget = Object.freeze({
      hunkId: row.hunkId,
      hunkIndex: row.hunkIndex,
      title: row.title,
      lineCount: row.lineCount,
      byteSize: row.byteSize,
      boundRepoId: capturedDiff.repoId,
      boundRepoPath: capturedDiff.repoPath,
      boundBasis: capturedDiff.basis,
      boundSourceFingerprint: capturedDiff.sourceFingerprint,
      boundExpectedStateVersion: capturedDiff.stateVersion,
      boundExpectedIndexVersion: capturedDiff.indexVersion,
    });
    return (action: HunkAction): void => {
      if (!componentAlive || !capturedHandler) {
        return;
      }
      if (liveHunkIdentityKey !== '' && liveHunkIdentityKey !== capturedIdentityKey) {
        return;
      }
      if (
        !hunkActionsEnabled ||
        diff.basis === 'Commit' ||
        effectiveHunkIdentityKey !== capturedIdentityKey ||
        onRequestHunkAction !== capturedHandler ||
        diff.repoId !== capturedDiff.repoId ||
        diff.repoPath !== capturedDiff.repoPath ||
        diff.basis !== capturedDiff.basis ||
        diff.sourceFingerprint !== capturedDiff.sourceFingerprint ||
        diff.stateVersion !== capturedDiff.stateVersion ||
        diff.indexVersion !== capturedDiff.indexVersion
      ) {
        return;
      }
      capturedHandler(frozenTarget, action);
    };
  }
</script>

<div
  class="unified-diff-root"
  data-testid="unified-diff-root"
  data-summary-only={diff.summaryOnly ? 'true' : 'false'}
  data-highlight-pending={highlightPending ? 'true' : 'false'}
  data-highlight-lang={highlightLanguage ?? ''}
>
  {#if showSummaryBanner}
    <section
      class="summary-banner"
      data-testid="unified-diff-summary-banner"
      role="status"
      aria-live="polite"
    >
      <div class="summary-banner-header">
        <strong class="summary-title">大体积 Diff 摘要保护已启用</strong>
        <span class="summary-metrics" data-testid="unified-diff-summary-metrics">
          {diff.totalLines} 行 · {formatByteSize(diff.totalBytes)} · 最长单行 {diff.maxLineChars} 字符
          {#if diff.chunks.length > 0}
            · 已展开 {loadedChunkCount} / {diff.chunks.length} 分片
          {/if}
        </span>
      </div>

      {#if diff.truncatedReasons.length > 0}
        <ul class="truncated-reason-list" data-testid="unified-diff-truncated-reasons">
          {#each diff.truncatedReasons as reason (reason)}
            <li class="truncated-reason-pill" data-truncated-reason={reason}>
              {formatTruncatedReasonLabel(reason)} ({reason})
            </li>
          {/each}
        </ul>
      {/if}

      {#if diff.contentText}
        <p class="summary-content-text" data-testid="unified-diff-summary-text">
          {diff.contentText}
        </p>
      {:else if diff.chunks.length > 0}
        <p class="summary-hint">
          默认折叠以避免 IPC 与渲染阻塞，点击下方各 Hunk/分片按钮即可按需展开查看完整内容。
        </p>
      {/if}
    </section>
  {/if}

  {#if effectiveIgnoreWhitespace}
    <div class="whitespace-banner" data-testid="unified-diff-ignore-whitespace-banner" role="note">
      当前已开启「忽略空白变更 (Ignore Whitespace)」，仅用于阅读对比，局部 Patch 写入已禁用以防行号偏移。
    </div>
  {/if}

  {#if allRows.length === 0}
    <div class="empty-diff-state" data-testid="unified-diff-empty">
      {#if diff.summaryOnly && diff.contentText}
        <span>此文件超出按片索引上限，仅提供上方统计摘要。</span>
      {:else}
        <strong class="empty-diff-headline">{emptyBasisGuidance.headline}</strong>
        <p class="empty-diff-detail">{emptyBasisGuidance.detail}</p>
        {#if emptyBasisGuidance.recommendedBasis !== null && emptyBasisGuidance.recommendedActionLabel !== null && onSwitchBasis}
          <button
            type="button"
            class="diff-inline-btn empty-diff-switch-btn"
            data-testid="diff-empty-switch-basis-btn"
            data-target-basis={emptyBasisGuidance.recommendedBasis}
            onclick={() => {
              if (emptyBasisGuidance.recommendedBasis !== null) {
                onSwitchBasis(emptyBasisGuidance.recommendedBasis);
              }
            }}
          >
            {emptyBasisGuidance.recommendedActionLabel}
          </button>
        {/if}
      {/if}
    </div>
  {:else}
    <div
      {@attach (node) => {
        scrollContainerEl = node;
        return () => {
          scrollContainerEl = null;
          resetProgrammaticScrollGuard(programmaticScrollGuard);
        };
      }}
      class="diff-viewport"
      data-testid="unified-diff-viewport"
      data-total-rows={allRows.length}
      data-rendered-rows={renderedItems.length}
      data-start-index={renderedStartIndex}
      data-end-index={renderedEndIndex}
      data-scroll-top={effectiveScrollTop}
      style={`height: ${safeViewportHeight}px;`}
      onscroll={handleViewportScroll}
      role="region"
      aria-label="Unified Diff 虚拟滚动内容区"
    >
      <div class="diff-virtual-canvas" style={`height: ${totalHeight}px;`}>
        {#each renderedItems as vItem (vItem.row.key)}
          {@const row = vItem.row}
          <div
            class="diff-virtual-row"
            data-virtual-index={vItem.index}
            style={`transform: translateY(${vItem.top}px); height: ${vItem.size}px;`}
          >
            {#if row.kind === 'hunk_header'}
              <div
                class="diff-hunk-header"
                data-testid="diff-hunk-header"
                data-hunk-id={row.hunkId}
                data-hunk-index={row.hunkIndex}
              >
                <span class="hunk-title" title={row.title}>{row.title}</span>
                <span class="hunk-meta">
                  {row.lineCount} 行 · {formatByteSize(row.byteSize)}
                  {#if row.totalChunks > 1}
                    · 分片 {row.loadedChunks}/{row.totalChunks}
                  {/if}
                </span>
                {#if (hunkActionsEnabled && onRequestHunkAction && diff.basis !== 'Commit') || (row.firstUnloadedSlice !== null && onExpandChunk)}
                  <div class="hunk-header-trailing">
                    {#if hunkActionsEnabled && onRequestHunkAction && diff.basis !== 'Commit'}
                      {#key `${effectiveHunkIdentityKey}|${row.hunkId}|${row.hunkIndex}`}
                        <HunkActions
                          basis={diff.basis}
                          hunkId={row.hunkId}
                          hunkIndex={row.hunkIndex}
                          hunkTitle={row.title}
                          identityKey={`${effectiveHunkIdentityKey}|${row.hunkId}|${row.hunkIndex}`}
                          ignoreWhitespace={effectiveIgnoreWhitespace}
                          busy={hunkActionBusy}
                          pendingAction={resolvePendingActionForHunk(row.hunkIndex)}
                          allowedActions={hunkAllowedActions}
                          untrackedDiscardHint={hunkUntrackedDiscardHint}
                          disabledReason={hunkDisabledReason}
                          onTriggerAction={createFrozenHunkTrigger(
                            row,
                            diff,
                            onRequestHunkAction,
                            effectiveHunkIdentityKey,
                          )}
                        />
                      {/key}
                    {/if}
                    {#if row.firstUnloadedSlice !== null && onExpandChunk}
                      <button
                        type="button"
                        class="diff-inline-btn"
                        data-testid={`diff-hunk-expand-btn-${row.hunkIndex}`}
                        disabled={row.isExpanding}
                        aria-busy={row.isExpanding ? 'true' : undefined}
                        onclick={() => {
                          if (row.firstUnloadedSlice !== null) {
                            triggerExpandChunk(row.firstUnloadedSlice);
                          }
                        }}
                      >
                        {row.isExpanding ? '展开中...' : '展开此块'}
                      </button>
                    {/if}
                  </div>
                {/if}
              </div>
            {:else if row.kind === 'chunk_expand'}
              <div
                class={['diff-chunk-expand', row.error !== null && 'diff-chunk-expand-error']}
                data-testid="diff-chunk-expand-row"
                data-hunk-id={row.hunkId}
                data-hunk-index={row.hunkIndex}
                data-chunk-index={row.chunkIndex}
              >
                <span class="chunk-expand-info">
                  分片 {row.chunkIndex + 1}/{row.totalChunks}（起始行偏移 {row.offsetLines} · {row.lineCount} 行 · {formatByteSize(row.byteSize)}）
                </span>
                {#if row.error !== null}
                  <span
                    class="chunk-error-text"
                    role="alert"
                    data-testid={`diff-chunk-error-${row.hunkIndex}-${row.chunkIndex}`}
                  >
                    [{row.error.code}] {row.error.message}
                  </span>
                {/if}
                <button
                  type="button"
                  class="diff-inline-btn"
                  data-testid={`diff-expand-chunk-btn-${row.hunkIndex}-${row.chunkIndex}`}
                  disabled={row.isExpanding || !onExpandChunk}
                  aria-busy={row.isExpanding ? 'true' : undefined}
                  onclick={() => triggerExpandChunk(row.slice)}
                >
                  {#if row.isExpanding}
                    正在加载分片...
                  {:else if row.error !== null}
                    重试展开分片
                  {:else}
                    展开分片
                  {/if}
                </button>
              </div>
            {:else}
              {@const tokens = lookupHighlightedTokens(highlightedLines, row.lineKey)}
              <div
                class={[
                  'diff-code-row',
                  row.line.kind === 'Addition' && 'diff-line-addition',
                  row.line.kind === 'Deletion' && 'diff-line-deletion',
                  row.line.kind === 'Context' && 'diff-line-context',
                  row.line.kind === 'NoNewline' && 'diff-line-nonewline',
                ]}
                data-testid="diff-line-row"
                data-line-kind={row.line.kind}
                data-hunk-id={row.line.hunkId}
                data-line-key={row.lineKey}
                data-old-line={row.line.oldLineNumber ?? ''}
                data-new-line={row.line.newLineNumber ?? ''}
              >
                <span class="gutter-num gutter-old" aria-hidden="true">
                  {row.line.oldLineNumber ?? ''}
                </span>
                <span class="gutter-num gutter-new" aria-hidden="true">
                  {row.line.newLineNumber ?? ''}
                </span>
                <span class="gutter-prefix" aria-hidden="true">
                  {getDiffLinePrefix(row.line.kind)}
                </span>
                <code class="diff-line-code diff-content">
                  {#if tokens && tokens.length > 0}
                    {#each tokens as token, tokenIdx (`${tokenIdx}:${token.offset}`)}
                      {@const tokenStyle = formatTokenStyle(token)}
                      <span class="diff-token" style={tokenStyle}>{token.content}</span>
                    {/each}
                  {:else}
                    {row.line.content}
                  {/if}
                </code>
              </div>
            {/if}
          </div>
        {/each}
      </div>
    </div>
  {/if}
</div>

<style>
  .unified-diff-root {
    display: flex;
    flex-direction: column;
    flex: 1;
    min-height: 0;
    background: var(--bg-panel);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-sm);
  }

  .summary-banner {
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
    padding: var(--space-2) var(--space-3);
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
    flex-shrink: 0;
  }

  .summary-banner-header {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
  }

  .summary-title {
    font-size: var(--font-size-sm);
    font-weight: 600;
  }

  .summary-metrics {
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
  }

  .truncated-reason-list {
    display: flex;
    flex-wrap: wrap;
    gap: var(--space-1);
    list-style: none;
    margin: 0;
    padding: 0;
  }

  .truncated-reason-pill {
    padding: var(--space-half) var(--space-2);
    border-radius: var(--radius-pill);
    border: var(--space-hairline) solid var(--border-strong);
    background: var(--bg-panel);
    color: var(--text-primary);
    font-size: var(--font-size-xs);
  }

  .summary-content-text,
  .summary-hint {
    margin: 0;
    font-size: var(--font-size-xs);
  }

  .whitespace-banner {
    padding: var(--space-1) var(--space-3);
    background: var(--bg-surface);
    color: var(--text-secondary);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
    font-size: var(--font-size-xs);
    flex-shrink: 0;
  }

  .empty-diff-state {
    display: flex;
    flex-direction: column;
    align-items: flex-start;
    gap: var(--space-1-5);
    padding: var(--space-3);
    color: var(--text-muted);
    font-size: var(--font-size-sm);
  }

  .empty-diff-headline {
    color: var(--text-secondary);
    font-size: var(--font-size-sm);
    font-weight: 600;
  }

  .empty-diff-detail {
    margin: 0;
    font-size: var(--font-size-xs);
    color: var(--text-muted);
  }

  .empty-diff-switch-btn {
    margin-left: 0;
  }

  .diff-viewport {
    position: relative;
    overflow: auto;
    flex: 1;
    min-height: 0;
    background: var(--bg-panel);
    overscroll-behavior: none;
  }

  .diff-virtual-canvas {
    position: relative;
    width: 100%;
    min-width: max-content;
  }

  .diff-virtual-row {
    position: absolute;
    top: 0;
    left: 0;
    width: 100%;
    box-sizing: border-box;
  }

  .diff-hunk-header {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    height: 100%;
    padding: 0 var(--space-2);
    background: var(--bg-surface);
    color: var(--text-secondary);
    border-top: var(--space-hairline) solid var(--border-subtle);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    user-select: none;
    -webkit-user-select: none;
  }

  .hunk-title {
    flex: 0 1 auto;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    font-weight: 600;
    color: var(--text-primary);
    white-space: nowrap;
  }

  .hunk-meta {
    color: var(--text-muted);
    white-space: nowrap;
  }

  .hunk-header-trailing {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1);
    margin-left: auto;
    flex-shrink: 0;
  }

  .diff-chunk-expand {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    height: 100%;
    padding: 0 var(--space-3);
    background: var(--bg-surface-hover);
    color: var(--text-secondary);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
    font-size: var(--font-size-xs);
    user-select: none;
    -webkit-user-select: none;
  }

  .diff-chunk-expand-error {
    background: var(--status-error-bg);
    color: var(--status-error-text);
  }

  .chunk-expand-info {
    font-family: var(--font-mono);
    white-space: nowrap;
  }

  .chunk-error-text {
    color: var(--status-error-text);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .diff-inline-btn {
    margin-left: auto;
    padding: var(--space-half) var(--space-2);
    border: var(--space-hairline) solid var(--border-strong);
    border-radius: var(--radius-sm);
    background: var(--bg-panel);
    color: var(--text-primary);
    font-size: var(--font-size-xs);
    cursor: pointer;
    flex-shrink: 0;
  }

  .diff-inline-btn:hover:not(:disabled) {
    background: var(--bg-surface-hover);
  }

  .diff-inline-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .diff-inline-btn:disabled {
    opacity: 0.55;
    cursor: not-allowed;
  }

  .diff-code-row {
    display: flex;
    align-items: center;
    height: 100%;
    font-family: var(--font-mono);
    font-size: var(--font-size-sm);
    white-space: pre;
  }

  .diff-line-context {
    background: var(--bg-panel);
    color: var(--text-primary);
  }

  .diff-line-addition {
    background: var(--diff-add-bg);
    color: var(--diff-add-text);
  }

  .diff-line-deletion {
    background: var(--diff-del-bg);
    color: var(--diff-del-text);
  }

  .diff-line-nonewline {
    background: var(--bg-surface);
    color: var(--text-muted);
    font-style: italic;
  }

  .gutter-num {
    display: inline-block;
    width: 5ch;
    padding: 0 var(--space-1);
    text-align: right;
    color: var(--text-muted);
    border-right: var(--space-hairline) solid var(--border-subtle);
    flex-shrink: 0;
    user-select: none;
    -webkit-user-select: none;
  }

  .gutter-prefix {
    display: inline-block;
    width: 2ch;
    text-align: center;
    font-weight: 600;
    flex-shrink: 0;
    user-select: none;
    -webkit-user-select: none;
  }

  .diff-line-code {
    display: inline-block;
    padding: 0 var(--space-2);
    font-family: var(--font-mono);
    white-space: pre;
    flex: 1;
  }

  .diff-token {
    white-space: pre;
  }
</style>
