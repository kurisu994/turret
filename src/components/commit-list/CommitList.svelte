<script module lang="ts">
  // 历史提交列表纯逻辑、类型与控制器统一由同目录 TS 模块提供，组件仅保留展示与交互接线
  export {
    DEFAULT_HISTORY_PAGE_LIMIT,
    DEFAULT_COMMIT_ROW_HEIGHT,
    DEFAULT_COMMIT_VIEWPORT_HEIGHT,
    DEFAULT_COMMIT_OVERSCAN,
    DEFAULT_LOAD_MORE_THRESHOLD_PX,
    type CommitHistoryFetcher,
    type CommitRefBadgeKind,
    type CommitRefBadge,
    type CommitRefFilterOption,
    type CommitListValidationFailureReason,
    type CommitListValidationResult,
    type ExpectedCommitHistoryContext,
    type CommitVirtualWindowOptions,
    type CommitVirtualWindowItem,
    type CommitVirtualWindowSlice,
    type CommitListKeyAction,
    type CommitListState,
    type CommitListControllerOptions,
    type CommitListController,
    type CommitListProps,
  } from './commit-list-types';
  export {
    normalizeCommitOid,
    clampHistoryPageLimit,
    deduplicateCommitEntries,
    parseCommitRefBadges,
    estimateCommitRefBadgeWidthPx,
    resolveCommitRefBadgeGroupBudgetPx,
    partitionCommitRefBadges,
    buildRefFilterOptions,
    formatCommitTimestamp,
    formatCommitIsoTimestamp,
    type CommitRefBadgePartition,
    type FormatCommitTimestampOptions,
  } from './commit-list-refs';
  export {
    computeCommitVirtualWindow,
    computeScrollTopToRevealIndex,
    shouldTriggerLoadMoreOnScroll,
    resolveCommitListKeyAction,
    validateCommitHistoryPageResponse,
    defaultCommitHistoryFetcher,
    type CommitListKeyActionOptions,
  } from './commit-list-virtual';
  export {
    COMMIT_GRAPH_PALETTE_SIZE,
    COMMIT_GRAPH_LANE_SPACING,
    COMMIT_GRAPH_MIN_LANE_SPACING,
    COMMIT_GRAPH_PADDING_X,
    COMMIT_GRAPH_MAX_NODE_OUTER_RADIUS,
    COMMIT_GRAPH_COMFORT_LANES,
    COMMIT_GRAPH_MAX_COLUMN_WIDTH,
    COMMIT_GRAPH_COMPACT_MAX_COLUMN_WIDTH,
    COMMIT_GRAPH_COMPACT_BREAKPOINT_PX,
    COMMIT_GRAPH_COMPACT_MEDIA_QUERY,
    sanitizeCommitParentOids,
    computeCommitGraphLayout,
    parseCssPixelWidth,
    resolveCommitGraphMaxColumnWidth,
    resolveEffectiveCommitGraphMaxColumnWidth,
    readDocumentCommitGraphMaxColumnWidth,
    detectCommitGraphMaxColumnWidth,
    subscribeCommitGraphMaxColumnWidth,
    computeCommitGraphGeometry,
    getCommitGraphLaneX,
    buildPassThroughLanePath,
    buildIncomingSegmentPath,
    buildOutgoingSegmentPath,
    getUnresolvedSegmentCapPoint,
    describeCommitGraphRow,
    type CommitGraphNodeKind,
    type CommitGraphIncomingKind,
    type CommitGraphOutgoingKind,
    type CommitGraphPassThroughLane,
    type CommitGraphIncomingSegment,
    type CommitGraphOutgoingSegment,
    type CommitGraphUnresolvedParent,
    type CommitGraphRow,
    type CommitGraphLayout,
    type CommitGraphLayoutOptions,
    type CommitGraphGeometry,
  } from './commit-graph-layout';
  export {
    COMMIT_AUTHOR_AVATAR_PALETTE_SIZE,
    extractAuthorInitials,
    hashAuthorNameToPaletteIndex,
    buildAuthorAvatarModel,
    type CommitAuthorAvatarModel,
  } from './commit-author-avatar';
  export { createCommitListController } from './commit-list-controller';
  export {
    buildHistoryContextMenuItems,
    computeHistoryMenuPosition,
    computeHistoryMenuPositionStyle,
    copyCommitShaToClipboard,
    generateHistoryMenuToken,
    handleHistoryMenuKeyDown,
    isEventInsideHistoryMenu,
    type HistoryClipboardWriter,
    type HistoryContextMenuActionId,
    type HistoryContextMenuGroup,
    type HistoryContextMenuItem,
    type HistoryContextMenuState,
    type HistoryMenuInvocationContext,
    type HistoryMenuPosition,
    type HistoryMenuPositionOptions,
  } from './history-menu-model';
</script>

<script lang="ts">
  // 历史提交虚拟滚动列表组件：游标分页、OID 去重、ref 筛选、上下键连选自动滚动、右键菜单与跨仓隔离
  import { tick, untrack } from 'svelte';
  import CommitListToolbar from './CommitListToolbar.svelte';
  import CommitListViewport from './CommitListViewport.svelte';
  import CommitListEmptyState from './CommitListEmptyState.svelte';
  import CommitListErrorBar from './CommitListErrorBar.svelte';
  import HistoryMenu from './HistoryMenu.svelte';
  import {
    buildHistoryContextMenuItems,
    copyCommitShaToClipboard,
    generateHistoryMenuToken,
    handleHistoryMenuKeyDown,
    isEventInsideHistoryMenu,
    type HistoryContextMenuItem,
    type HistoryContextMenuState,
    type HistoryMenuInvocationContext,
  } from './history-menu-model';
  import {
    type SvelteVirtualizer,
    type VirtualItem,
  } from '@tanstack/svelte-virtual';
  import type { CommandError } from '$lib/ipc';
  import type { CommitSummaryEntry } from '$lib/ipc_m11';
  import {
    DEFAULT_COMMIT_OVERSCAN,
    DEFAULT_COMMIT_ROW_HEIGHT,
    DEFAULT_COMMIT_VIEWPORT_HEIGHT,
    DEFAULT_HISTORY_PAGE_LIMIT,
    DEFAULT_LOAD_MORE_THRESHOLD_PX,
    type CommitListController,
    type CommitListProps,
    type CommitListState,
    type CommitRefFilterOption,
    type CommitVirtualWindowItem,
    type CommitVirtualWindowSlice,
  } from './commit-list-types';
  import {
    buildRefFilterOptions,
    normalizeCommitOid,
  } from './commit-list-refs';
  import {
    COMMIT_GRAPH_COMPACT_BREAKPOINT_PX,
    COMMIT_GRAPH_COMPACT_MAX_COLUMN_WIDTH,
    computeCommitGraphLayout,
    detectCommitGraphMaxColumnWidth,
    resolveCommitGraphMaxColumnWidth,
    resolveEffectiveCommitGraphMaxColumnWidth,
    subscribeCommitGraphMaxColumnWidth,
    type CommitGraphLayout,
  } from './commit-graph-layout';
  import {
    computeCommitVirtualWindow,
    mapVirtualItemsToCommitRows,
    resolveActiveCommitDescendantId,
  } from './commit-list-virtual';
  import { createCommitListController } from './commit-list-controller';
  import {
    attachCommitListVirtualizer,
    updateCommitListVirtualizerOptions,
  } from './commit-list-virtualizer';
  import {
    applyCommitListKeyDown,
    applyCommitListRefSelectChange,
    applyCommitListViewportScroll,
    focusCommitListboxContainer,
    scrollCommitIndexIntoView,
  } from './commit-list-interaction';
  import {
    resolveCommitListActiveEntries,
    resolveCommitListActiveRefName,
    resolveCommitListActiveSelectedOid,
    resolveCommitListEffectiveRepoId,
    resolveCommitListEffectiveScrollTop,
    resolveCommitListRenderedRange,
    resolveCommitListTotalHeight,
  } from './commit-list-view-model';
  import {
    createCommitListPropSyncState,
    syncCommitListContextParams,
    syncCommitListSelectedParam,
  } from './commit-list-sync';

  let {
    controller,
    repoId = undefined,
    refName = undefined,
    refs = null,
    refOptions = undefined,
    entries = undefined,
    selectedOid = undefined,
    autoSelectFirst = false,
    autoLoad = true,
    refreshSeq = undefined,
    pageLimit = DEFAULT_HISTORY_PAGE_LIMIT,
    viewportHeight = DEFAULT_COMMIT_VIEWPORT_HEIGHT,
    rowHeight = DEFAULT_COMMIT_ROW_HEIGHT,
    graphMaxColumnWidth = undefined,
    overscan = DEFAULT_COMMIT_OVERSCAN,
    initialScrollTop = 0,
    loadMoreThresholdPx = DEFAULT_LOAD_MORE_THRESHOLD_PX,
    fetcher = undefined,
    focus = undefined,
    onSelectCommit = undefined,
    onRefChange = undefined,
    headKind = undefined,
    operationKind = 'None',
    isWriteBlocked = false,
    writeBlockedReason = null,
    needsRecovery = false,
    recoveryReason = null,
    onCopyCommitSha = undefined,
    onCheckoutCommit = undefined,
    onNewBranchFromCommit = undefined,
    onNewTagFromCommit = undefined,
    onRequestRevertCommit = undefined,
    onRequestResetCommit = undefined,
  }: CommitListProps = $props();

  let contextMenu = $state<HistoryContextMenuState | null>(null);
  let menuElement = $state<HTMLDivElement | null>(null);

  let ownedController = $state<CommitListController | null>(null);
  let controllerVersion = $state<number>(0);

  let localRefName = $state<string | null>(null);
  let localSelectedOid = $state<string | null>(null);
  let responsiveGraphMaxColumnWidth = $state<number>(detectCommitGraphMaxColumnWidth());

  let scrollContainerEl = $state<HTMLDivElement | null>(null);
  let viewportClientWidth = $state<number | null>(null);
  let viewportWindowWidth = $state<number | null>(
    typeof window !== 'undefined' &&
      typeof window.innerWidth === 'number' &&
      Number.isFinite(window.innerWidth) &&
      window.innerWidth > 0
      ? window.innerWidth
      : null,
  );
  let userScrollTop = $state<number | null>(null);
  let tanstackItems = $state<readonly VirtualItem[] | null>(null);
  let tanstackTotalSize = $state<number | null>(null);
  let virtualizerReady = $state<boolean>(false);
  let virtualizerRef: SvelteVirtualizer<HTMLDivElement, HTMLDivElement> | null = null;

  const propSyncState = createCommitListPropSyncState();

  const isRefControlled = $derived<boolean>(
    refName !== undefined && onRefChange !== undefined,
  );
  const isSelectionControlled = $derived<boolean>(
    selectedOid !== undefined && onSelectCommit !== undefined,
  );
  const shouldOwnController = $derived<boolean>(
    controller === undefined && entries === undefined,
  );

  const safeRowHeight = $derived<number>(
    Number.isFinite(rowHeight) && rowHeight > 0 ? rowHeight : DEFAULT_COMMIT_ROW_HEIGHT,
  );
  const safeViewportHeight = $derived<number>(
    Number.isFinite(viewportHeight) && viewportHeight > 0
      ? viewportHeight
      : DEFAULT_COMMIT_VIEWPORT_HEIGHT,
  );
  const safeOverscan = $derived<number>(
    Number.isFinite(overscan) && overscan >= 0 ? Math.floor(overscan) : DEFAULT_COMMIT_OVERSCAN,
  );
  const hasExplicitGraphMaxColumnWidth = $derived<boolean>(
    typeof graphMaxColumnWidth === 'number' &&
      Number.isFinite(graphMaxColumnWidth) &&
      graphMaxColumnWidth > 0,
  );
  const effectiveGraphMaxColumnWidth = $derived<number>(
    hasExplicitGraphMaxColumnWidth
      ? resolveCommitGraphMaxColumnWidth({
          explicitMaxColumnWidth: graphMaxColumnWidth,
        })
      : resolveEffectiveCommitGraphMaxColumnWidth({
          baseMaxColumnWidth: responsiveGraphMaxColumnWidth,
          availableRowWidthPx: viewportClientWidth,
          isCompactViewport:
            responsiveGraphMaxColumnWidth <=
              COMMIT_GRAPH_COMPACT_MAX_COLUMN_WIDTH ||
            (viewportWindowWidth !== null &&
              viewportWindowWidth <= COMMIT_GRAPH_COMPACT_BREAKPOINT_PX),
        }),
  );

  // 监听 <= 960px 窄窗断点变化，实时同步提交图最大列宽（96px / 124px），卸载时自动清理监听
  $effect(() => {
    if (hasExplicitGraphMaxColumnWidth) {
      return;
    }
    return subscribeCommitGraphMaxColumnWidth((nextWidth) => {
      responsiveGraphMaxColumnWidth = nextWidth;
    });
  });

  // 客户端按需自建内部控制器，并在依赖实例变化或组件卸载时释放
  $effect(() => {
    if (!shouldOwnController) {
      ownedController = null;
      return;
    }
    const currentFetcher = fetcher;
    const currentLimit = pageLimit;
    const currentAutoSelect = autoSelectFirst;
    const created = untrack(() =>
      createCommitListController({
        fetcher: currentFetcher,
        pageLimit: currentLimit,
        autoSelectFirst: currentAutoSelect,
        onAutoSelect: (entry) => {
          onSelectCommit?.(entry);
        },
      }),
    );
    ownedController = created;
    return () => {
      created.dispose();
      if (ownedController === created) {
        ownedController = null;
      }
    };
  });

  const activeController = $derived<CommitListController | null>(
    controller ?? ownedController,
  );

  // 订阅控制器状态快照变更，使用 untrack 避免响应式循环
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

  // 同步外部 repoId、refName 与定向刷新序号 refreshSeq 到控制器，切仓时重置滚动位置并清空旧选择，同仓刷新保留实例与有效选中（R1-P1-12 / R1-P1-15）
  $effect(() => {
    const current = activeController;
    const hasRepoIdProp = repoId !== undefined;
    const nextRepoId =
      typeof repoId === 'string' && repoId.trim().length > 0 ? repoId.trim() : null;
    const nextRefProp = refName;
    const nextRefreshSeq = refreshSeq;
    const refControlled = isRefControlled;
    const selectionControlled = isSelectionControlled;
    const shouldAutoLoad = autoLoad;

    untrack(() => {
      syncCommitListContextParams({
        current,
        state: propSyncState,
        hasRepoIdProp,
        nextRepoId,
        nextRefProp,
        nextRefreshSeq,
        refControlled,
        selectionControlled,
        shouldAutoLoad,
        localRefName,
        scrollContainerEl,
        onSetLocalRefName: (value) => {
          localRefName = value;
        },
        onSetUserScrollTop: (value) => {
          userScrollTop = value;
        },
        onSetLocalSelectedOid: (value) => {
          localSelectedOid = value;
        },
        onSelectCommit,
      });
    });
  });

  // 同步外部 selectedOid prop 到内部控制器（跳过与控制器当前值一致的冗余同步，防止受控初始 null 误推进 selectionSeq，R1-P1-12）
  $effect(() => {
    const current = activeController;
    const nextSelectedProp = selectedOid;
    const selectionControlled = isSelectionControlled;

    untrack(() => {
      syncCommitListSelectedParam({
        current,
        state: propSyncState,
        selectedOid: nextSelectedProp,
        selectionControlled,
        onSetLocalSelectedOid: (value) => {
          localSelectedOid = value;
        },
      });
    });
  });

  const controllerState = $derived.by<CommitListState | null>(() => {
    void controllerVersion;
    return activeController !== null ? activeController.getState() : null;
  });

  const effectiveRepoId = $derived<string | null>(
    resolveCommitListEffectiveRepoId(repoId, controllerState),
  );

  const activeEntries = $derived<readonly CommitSummaryEntry[]>(
    resolveCommitListActiveEntries(entries, controllerState),
  );

  // 基于完整已加载提交列表全量计算确定性提交图拓扑：
  // 翻页追加、切换分支、切换仓库或刷新时自动重算，供虚拟滚动行 O(1) 读取且零缓存残留
  const graphLayout = $derived<CommitGraphLayout>(
    computeCommitGraphLayout(activeEntries),
  );

  const keyboardPageStep = $derived<number>(
    Math.max(1, Math.floor(safeViewportHeight / safeRowHeight)),
  );

  const activeRefName = $derived<string | null>(
    resolveCommitListActiveRefName({
      isRefControlled,
      refName,
      controllerState,
      localRefName,
    }),
  );

  const activeSelectedOid = $derived<string | null>(
    resolveCommitListActiveSelectedOid({
      isSelectionControlled,
      selectedOid,
      controllerState,
      localSelectedOid,
    }),
  );

  const isLoadingInitial = $derived<boolean>(controllerState?.loadingInitial ?? false);
  const isLoadingMore = $derived<boolean>(controllerState?.loadingMore ?? false);
  const hasMore = $derived<boolean>(controllerState?.hasMore ?? false);
  const activeError = $derived<CommandError | null>(controllerState?.error ?? null);

  const effectiveRefOptions = $derived<CommitRefFilterOption[]>(
    buildRefFilterOptions(refs, refOptions, activeRefName),
  );

  const effectiveScrollTop = $derived<number>(
    resolveCommitListEffectiveScrollTop(userScrollTop, initialScrollTop),
  );

  const fallbackWindow = $derived<CommitVirtualWindowSlice<CommitSummaryEntry>>(
    computeCommitVirtualWindow(activeEntries, {
      scrollTop: effectiveScrollTop,
      viewportHeight: safeViewportHeight,
      rowHeight: safeRowHeight,
      overscan: safeOverscan,
    }),
  );

  const renderedItems = $derived.by<CommitVirtualWindowItem<CommitSummaryEntry>[]>(() => {
    if (tanstackItems !== null && tanstackItems.length > 0) {
      const mapped = mapVirtualItemsToCommitRows(activeEntries, tanstackItems);
      if (mapped.length > 0) {
        return mapped;
      }
    }
    return fallbackWindow.items;
  });

  const totalHeight = $derived<number>(
    resolveCommitListTotalHeight({
      tanstackTotalSize,
      tanstackItemCount: tanstackItems !== null ? tanstackItems.length : 0,
      fallbackTotalHeight: fallbackWindow.totalHeight,
    }),
  );

  const renderedRange = $derived(resolveCommitListRenderedRange(renderedItems));
  const renderedStartIndex = $derived<number>(renderedRange.startIndex);
  const renderedEndIndex = $derived<number>(renderedRange.endIndex);

  const activeDescendantId = $derived<string | undefined>(
    resolveActiveCommitDescendantId(activeEntries, activeSelectedOid),
  );

  const contextMenuItems = $derived<readonly HistoryContextMenuItem[]>(
    contextMenu === null
      ? []
      : buildHistoryContextMenuItems({
          entry: contextMenu.entry,
          hasActiveRepo: effectiveRepoId !== null,
          headKind,
          operationKind,
          isWriteBlocked,
          writeBlockedReason,
          needsRecovery,
          recoveryReason,
          hasCheckoutHandler: onCheckoutCommit !== undefined,
          hasNewBranchHandler: onNewBranchFromCommit !== undefined,
          hasNewTagHandler: onNewTagFromCommit !== undefined,
          hasRevertHandler: onRequestRevertCommit !== undefined,
          hasResetHandler: onRequestResetCommit !== undefined,
        }),
  );

  // 切换仓库或切换 ref 时立即关闭残留的历史右键菜单，防止跨仓错派
  $effect(() => {
    void effectiveRepoId;
    void activeRefName;
    untrack(() => {
      if (contextMenu !== null) {
        contextMenu = null;
      }
    });
  });

  // 菜单打开时监听外部点击自动关闭
  $effect(() => {
    if (contextMenu === null || typeof window === 'undefined') {
      return;
    }
    const handlePointerDown = (event: Event): void => {
      if (!isEventInsideHistoryMenu(event, menuElement)) {
        contextMenu = null;
      }
    };
    window.addEventListener('pointerdown', handlePointerDown, true);
    window.addEventListener('mousedown', handlePointerDown, true);
    return () => {
      window.removeEventListener('pointerdown', handlePointerDown, true);
      window.removeEventListener('mousedown', handlePointerDown, true);
    };
  });

  // 同步宿主视口宽度以与 CSS `@media (max-width: 960px)` 的徽章组 42%/58% 断点保持严格一致（P2-04）
  $effect(() => {
    if (typeof window === 'undefined') {
      return;
    }
    const syncWindowWidth = (): void => {
      const next = window.innerWidth;
      if (typeof next === 'number' && Number.isFinite(next) && next > 0) {
        viewportWindowWidth = next;
      }
    };
    syncWindowWidth();
    window.addEventListener('resize', syncWindowWidth);
    return () => {
      window.removeEventListener('resize', syncWindowWidth);
    };
  });

  // 监测提交列表容器实际可用宽度，驱动各行引用徽章组按实际空间精确折叠为完整可见项 + `+N` 入口
  $effect(() => {
    const el = scrollContainerEl;
    if (el === null) {
      viewportClientWidth = null;
      return;
    }
    const updateWidth = (): void => {
      const measured = el.clientWidth;
      if (typeof measured === 'number' && Number.isFinite(measured) && measured > 0) {
        viewportClientWidth = measured;
      }
    };
    updateWidth();
    if (typeof ResizeObserver === 'undefined') {
      return;
    }
    const observer = new ResizeObserver(() => {
      updateWidth();
    });
    observer.observe(el);
    return () => {
      observer.disconnect();
    };
  });

  // 浏览器运行时挂载 @tanstack/svelte-virtual；在 SSR/jsdom 受限环境下安全降级到 fallbackWindow
  $effect(() => {
    if (typeof window === 'undefined' || scrollContainerEl === null) {
      virtualizerRef = null;
      virtualizerReady = false;
      tanstackItems = null;
      tanstackTotalSize = null;
      return;
    }

    const hostEl = scrollContainerEl;
    const initCount = untrack(() => activeEntries.length);
    const initSize = untrack(() => safeRowHeight);
    const initScan = untrack(() => safeOverscan);
    const initHeight = untrack(() => safeViewportHeight);
    const initOffset = untrack(() => effectiveScrollTop);

    return attachCommitListVirtualizer({
      hostEl,
      count: initCount,
      rowHeight: initSize,
      overscan: initScan,
      viewportHeight: initHeight,
      initialOffset: initOffset,
      onSnapshot: (snapshot) => {
        virtualizerRef = snapshot.virtualizer;
        virtualizerReady = snapshot.ready;
        tanstackItems = snapshot.items;
        tanstackTotalSize = snapshot.totalSize;
      },
    });
  });

  // 列表条目或尺寸变化时增量更新虚拟化器参数，不重建滚动容器实例
  $effect(() => {
    if (!virtualizerReady) {
      return;
    }
    const count = activeEntries.length;
    const estSize = safeRowHeight;
    const scan = safeOverscan;
    const vpHeight = safeViewportHeight;
    untrack(() => {
      updateCommitListVirtualizerOptions(virtualizerRef, {
        count,
        rowHeight: estSize,
        overscan: scan,
        viewportHeight: vpHeight,
      });
    });
  });

  function scrollIndexIntoView(index: number): void {
    scrollCommitIndexIntoView({
      index,
      container: scrollContainerEl,
      effectiveScrollTop,
      rowHeight: safeRowHeight,
      viewportHeight: safeViewportHeight,
      totalCount: activeEntries.length,
      virtualizer: virtualizerRef,
      onSetUserScrollTop: (value) => {
        userScrollTop = value;
      },
    });
  }

  function handleRowMouseDown(event: MouseEvent): void {
    event.preventDefault();
    focusCommitListboxContainer(scrollContainerEl);
  }

  function handleSelectEntry(
    entry: CommitSummaryEntry,
    index: number,
    reveal: boolean,
    ensureFocus = true,
  ): void {
    if (ensureFocus) {
      focusCommitListboxContainer(scrollContainerEl);
    }
    focus?.setScope('commit_list', { isTextInputFocused: false });
    focus?.setSelectedCommitDetailsText(`${entry.shortOid} ${entry.subject}`);

    // 无论受控与否均立即同步到控制器以递增 selectionSeq，防止点击与父 prop 回流间的微任务窗口被迟到刷新抢选（R1-P1-12）
    if (activeController !== null) {
      activeController.selectCommit(entry.oid);
    } else if (!isSelectionControlled) {
      localSelectedOid = normalizeCommitOid(entry.oid);
    }
    if (reveal) {
      scrollIndexIntoView(index);
    }
    onSelectCommit?.(entry);
  }

  function handleRefSelectChange(event: Event & { currentTarget: HTMLSelectElement }): void {
    applyCommitListRefSelectChange({
      event,
      scrollContainerEl,
      isRefControlled,
      activeController,
      autoLoad,
      onRefChange,
      onSetUserScrollTop: (value) => {
        userScrollTop = value;
      },
      onSetLocalRefName: (value) => {
        localRefName = value;
      },
    });
  }

  function handleViewportScroll(event: UIEvent & { currentTarget: HTMLDivElement }): void {
    applyCommitListViewportScroll({
      el: event.currentTarget,
      safeViewportHeight,
      totalHeight,
      loadMoreThresholdPx,
      hasMore,
      loadingInitial: isLoadingInitial,
      loadingMore: isLoadingMore,
      activeController,
      onSetUserScrollTop: (value) => {
        userScrollTop = value;
      },
    });
  }

  function closeHistoryMenu(restoreFocus = false): void {
    contextMenu = null;
    if (restoreFocus) {
      focusCommitListboxContainer(scrollContainerEl);
    }
  }

  function openHistoryMenuForEntry(
    entry: CommitSummaryEntry,
    rowIndex: number,
    clientX: number,
    clientY: number,
  ): void {
    handleSelectEntry(entry, rowIndex, false, false);
    contextMenu = {
      menuToken: generateHistoryMenuToken(),
      repoId: effectiveRepoId,
      entry,
      rowIndex,
      clientX,
      clientY,
    };
    void tick().then(() => {
      const firstEnabled = menuElement?.querySelector<HTMLButtonElement>(
        'button[role="menuitem"]:not(:disabled)',
      );
      if (firstEnabled) {
        firstEnabled.focus?.();
      } else {
        menuElement?.focus?.();
      }
    });
  }

  function handleRowContextMenu(
    entry: CommitSummaryEntry,
    rowIndex: number,
    event: MouseEvent,
  ): void {
    openHistoryMenuForEntry(
      entry,
      rowIndex,
      typeof event.clientX === 'number' ? event.clientX : 0,
      typeof event.clientY === 'number' ? event.clientY : 0,
    );
  }

  function dispatchHistoryMenuAction(
    item: HistoryContextMenuItem,
    invocation?: HistoryMenuInvocationContext,
  ): void {
    const activeMenu = invocation?.contextMenu ?? contextMenu;
    if (activeMenu === null || item.disabled) {
      return;
    }
    if (
      contextMenu !== null &&
      invocation !== undefined &&
      invocation.menuToken !== contextMenu.menuToken
    ) {
      return;
    }
    const targetEntry = activeMenu.entry;
    closeHistoryMenu(false);

    switch (item.id) {
      case 'copy_sha':
        void copyCommitShaToClipboard(targetEntry.oid).then((copied) => {
          onCopyCommitSha?.(targetEntry, copied);
        });
        break;
      case 'checkout_commit':
        onCheckoutCommit?.(targetEntry);
        break;
      case 'new_branch_from_commit':
        onNewBranchFromCommit?.(targetEntry);
        break;
      case 'revert_commit':
        onRequestRevertCommit?.(targetEntry);
        break;
      case 'reset_to_commit':
        onRequestResetCommit?.(targetEntry);
        break;
      case 'new_tag_from_commit':
        onNewTagFromCommit?.(targetEntry);
        break;
    }
  }

  function handleHistoryMenuKeyDownEvent(
    event: KeyboardEvent,
    invocation?: HistoryMenuInvocationContext,
  ): void {
    if (
      contextMenu === null ||
      (invocation !== undefined &&
        invocation.menuToken !== contextMenu.menuToken)
    ) {
      return;
    }
    handleHistoryMenuKeyDown({
      event,
      items: contextMenuItems,
      menuElement,
      onClose: (restoreFocus) => closeHistoryMenu(restoreFocus),
      onDispatch: (item) => dispatchHistoryMenuAction(item, invocation),
    });
  }

  function handleListKeyDown(event: KeyboardEvent): void {
    if (
      event.key === 'ContextMenu' ||
      (event.key === 'F10' && event.shiftKey)
    ) {
      if (activeEntries.length > 0) {
        const selectedIdx =
          activeSelectedOid !== null
            ? activeEntries.findIndex(
                (item) => normalizeCommitOid(item.oid) === activeSelectedOid,
              )
            : 0;
        const targetIdx = selectedIdx >= 0 ? selectedIdx : 0;
        const targetEntry = activeEntries[targetIdx];
        if (targetEntry !== undefined) {
          event.preventDefault();
          event.stopPropagation();
          openHistoryMenuForEntry(targetEntry, targetIdx, 0, 0);
          return;
        }
      }
    }
    applyCommitListKeyDown({
      event,
      entries: activeEntries,
      activeSelectedOid,
      activeController,
      hasMore,
      loadingInitial: isLoadingInitial,
      loadingMore: isLoadingMore,
      pageStep: keyboardPageStep,
      onSelectEntry: handleSelectEntry,
    });
  }

  function handleRefreshClick(): void {
    if (activeController !== null) {
      void activeController.refresh();
    }
  }
</script>

<section
  class="commit-list-root"
  data-testid="commit-list-root"
  data-focus-scope="commit_list"
  data-repo-id={effectiveRepoId ?? ''}
  data-ref-name={activeRefName ?? ''}
  data-entry-count={activeEntries.length}
  data-has-more={hasMore ? 'true' : 'false'}
  aria-label="提交历史列表"
  onfocusin={() => focus?.setScope('commit_list', { isTextInputFocused: false })}
>
  <CommitListToolbar
    {activeRefName}
    {effectiveRefOptions}
    {effectiveRepoId}
    {entries}
    {activeEntries}
    {hasMore}
    {activeController}
    {isLoadingInitial}
    onRefSelectChange={handleRefSelectChange}
    onRefresh={handleRefreshClick}
  />

  {#if activeError !== null}
    <CommitListErrorBar
      {activeError}
      hasController={activeController !== null}
      onRetry={handleRefreshClick}
    />
  {/if}

  <div class="commit-list-body">
    {#if activeEntries.length === 0}
      <CommitListEmptyState
        noRepo={effectiveRepoId === null && entries === undefined}
        loading={isLoadingInitial}
      />
    {:else}
      <CommitListViewport
        {activeEntries}
        {renderedItems}
        {graphLayout}
        graphMaxColumnWidth={effectiveGraphMaxColumnWidth}
        availableRowWidth={viewportClientWidth}
        windowWidth={viewportWindowWidth}
        {activeSelectedOid}
        {refs}
        {activeDescendantId}
        {safeViewportHeight}
        {totalHeight}
        {renderedStartIndex}
        {renderedEndIndex}
        {hasMore}
        {isLoadingMore}
        {isLoadingInitial}
        canLoadMore={activeController !== null}
        onScrollContainerChange={(node) => {
          scrollContainerEl = node;
        }}
        onViewportScroll={handleViewportScroll}
        onListKeyDown={handleListKeyDown}
        onRowMouseDown={handleRowMouseDown}
        onSelectEntry={handleSelectEntry}
        onRowContextMenu={handleRowContextMenu}
        onLoadMore={() => { if (activeController !== null) { void activeController.loadMore(); } }}
      />
    {/if}

    {#if contextMenu !== null}
      <HistoryMenu
        {contextMenu}
        items={contextMenuItems}
        onAction={dispatchHistoryMenuAction}
        onKeyDown={handleHistoryMenuKeyDownEvent}
        onMenuElementChange={(el) => {
          menuElement = el;
        }}
      />
    {/if}
  </div>
</section>

<style>
  .commit-list-root {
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

  .commit-list-body {
    position: relative;
    display: flex;
    flex-direction: column;
    flex: 1;
    min-height: 0;
  }
</style>
