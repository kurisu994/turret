<script lang="ts">
  // 提交历史单行：左侧精确对齐行高的 SVG 提交图 + 右侧引用徽标、标题、本地确定性头像、作者、短 SHA 与日期
  import { untrack } from 'svelte';
  import type { CommitSummaryEntry, RefTreeSnapshot } from '$lib/ipc_m11';
  import CommitAuthorAvatar from './CommitAuthorAvatar.svelte';
  import CommitGraphCell from './CommitGraphCell.svelte';
  import {
    COMMIT_GRAPH_COMPACT_BREAKPOINT_PX,
    COMMIT_GRAPH_COMPACT_MAX_COLUMN_WIDTH,
    COMMIT_GRAPH_MAX_COLUMN_WIDTH,
    computeCommitGraphGeometry,
    computeCommitGraphLayout,
    resolveEffectiveCommitGraphMaxColumnWidth,
    type CommitGraphRow,
  } from './commit-graph-layout';
  import {
    COMMIT_ROW_OVERFLOW_COMPACT_PAD_RIGHT_PX,
    estimateCommitRefOverflowPillWidthPx,
    formatCommitIsoTimestamp,
    formatCommitTimestamp,
    normalizeCommitOid,
    parseCommitRefBadges,
    partitionCommitRefBadges,
    resolveCommitRefBadgeGroupBudgetPx,
    type CommitRefBadgePartition,
  } from './commit-list-refs';

  let {
    entry,
    virtualIndex,
    top,
    size,
    activeSelectedOid,
    refs,
    graphRow = undefined,
    graphMaxLanes = undefined,
    graphMaxColumnWidth = undefined,
    availableRowWidth = undefined,
    windowWidth = undefined,
    onMouseDown,
    onActivate,
    onContextMenu = undefined,
    onListKeyDown,
  }: {
    entry: CommitSummaryEntry;
    virtualIndex: number;
    top: number;
    size: number;
    activeSelectedOid: string | null;
    refs: RefTreeSnapshot | null | undefined;
    graphRow?: CommitGraphRow;
    graphMaxLanes?: number;
    graphMaxColumnWidth?: number;
    /** 可选当前提交列表行容器可用宽度（像素），用于精确决定引用徽章折叠与 `+N` 入口 */
    availableRowWidth?: number | null;
    /** 可选当前窗口宽度（像素），与 CSS `@media (max-width: 960px)` 断点严格对齐（P2-04） */
    windowWidth?: number | null;
    onMouseDown: (event: MouseEvent) => void;
    onActivate: (
      entry: CommitSummaryEntry,
      index: number,
      reveal: boolean,
      ensureFocus?: boolean,
    ) => void;
    onContextMenu?: (
      entry: CommitSummaryEntry,
      index: number,
      event: MouseEvent,
    ) => void;
    onListKeyDown: (event: KeyboardEvent) => void;
  } = $props();

  const isSelected = $derived(
    activeSelectedOid !== null &&
      normalizeCommitOid(entry.oid) === activeSelectedOid,
  );
  const badges = $derived(
    parseCommitRefBadges(entry.refBadges, {
      isHead: entry.isHead,
      refs,
    }),
  );
  const resolvedGraphRow = $derived<CommitGraphRow>(
    graphRow ?? computeCommitGraphLayout([entry]).rows[0],
  );
  const effectiveMaxLanes = $derived<number>(
    graphMaxLanes ?? resolvedGraphRow.maxLanes,
  );
  // 严格以真实拓扑父节点为准，快进单父提交绝不渲染虚假 Merge 徽标
  const isMergeCommit = $derived(resolvedGraphRow.isMerge);
  const isRootCommit = $derived(resolvedGraphRow.isRoot);
  let subjectLineEl = $state<HTMLDivElement | null>(null);
  let measuredSubjectLineWidth = $state<number | null>(null);

  const effectiveGraphMaxColumnWidth = $derived<number>(
    typeof graphMaxColumnWidth === 'number' &&
      Number.isFinite(graphMaxColumnWidth) &&
      graphMaxColumnWidth > 0
      ? graphMaxColumnWidth
      : resolveEffectiveCommitGraphMaxColumnWidth({
          baseMaxColumnWidth:
            typeof windowWidth === 'number' &&
            Number.isFinite(windowWidth) &&
            windowWidth > 0 &&
            windowWidth <= COMMIT_GRAPH_COMPACT_BREAKPOINT_PX
              ? COMMIT_GRAPH_COMPACT_MAX_COLUMN_WIDTH
              : COMMIT_GRAPH_MAX_COLUMN_WIDTH,
          availableRowWidthPx: availableRowWidth,
          isCompactViewport:
            typeof windowWidth === 'number' &&
            Number.isFinite(windowWidth) &&
            windowWidth > 0 &&
            windowWidth <= COMMIT_GRAPH_COMPACT_BREAKPOINT_PX,
        }),
  );

  const graphColumnWidthPx = $derived<number>(
    computeCommitGraphGeometry(
      effectiveMaxLanes,
      size,
      effectiveGraphMaxColumnWidth,
    ).width,
  );
  const badgeBudget = $derived(
    resolveCommitRefBadgeGroupBudgetPx({
      availableRowWidthPx: availableRowWidth,
      windowWidthPx: windowWidth,
      measuredSubjectLineWidthPx: measuredSubjectLineWidth,
      graphColumnWidthPx,
      hasKindTag: isMergeCommit || isRootCommit,
    }),
  );
  const badgePartition = $derived<CommitRefBadgePartition>(
    partitionCommitRefBadges(badges, {
      availableGroupWidthPx: badgeBudget.groupBudgetPx,
      maxBadgeWidthPx: badgeBudget.maxBadgeWidthPx,
    }),
  );
  // UI-3 / P2-4：为两位/三位 `+N`（如 +10、+128）确保组容器外框至少容纳完整溢出徽章；
  // 当多位数溢出徽章超出基础组宽预算（如 280px 八泳道 Merge 下 +128 需 34px > 28px）时，
  // 激活本行紧凑右侧留白与标题行内间距（不移动图列与左侧对齐），确保按最大标签宽 44px 核算标题保底 >= 96px
  const overflowBadgeMinWidthPx = $derived<number>(
    badgePartition.hidden.length > 0
      ? estimateCommitRefOverflowPillWidthPx(badgePartition.hidden.length)
      : 0,
  );
  const isOverflowCompactRow = $derived<boolean>(
    overflowBadgeMinWidthPx > badgeBudget.groupBudgetPx,
  );
  const effectiveBadgeGroupMaxWidthPx = $derived<number>(
    Math.max(badgeBudget.groupBudgetPx, overflowBadgeMinWidthPx),
  );

  // 客户端挂载后优先测量真实 `.commit-subject-line` 容器宽度，使徽章折叠与 CSS 实际百分比基准严格同源（P2-04 / P2-4）
  $effect(() => {
    const el = subjectLineEl;
    if (el === null) {
      measuredSubjectLineWidth = null;
      return;
    }
    const updateSubjectLineWidth = (): void => {
      const measured = el.clientWidth;
      if (
        typeof measured === 'number' &&
        Number.isFinite(measured) &&
        measured > 0
      ) {
        // 若当前行已启用多位数溢出紧凑右内边距，还原为标准右内边距下的基准宽，防止 ResizeObserver 往返震荡
        const isCompactPad = untrack(() => isOverflowCompactRow);
        const isCompactVp =
          typeof windowWidth === 'number' &&
          Number.isFinite(windowWidth) &&
          windowWidth > 0 &&
          windowWidth <= COMMIT_GRAPH_COMPACT_BREAKPOINT_PX;
        const padRightDelta = isCompactPad
          ? (isCompactVp ? 8 : 12) - COMMIT_ROW_OVERFLOW_COMPACT_PAD_RIGHT_PX
          : 0;
        measuredSubjectLineWidth = Math.max(1, measured - padRightDelta);
      }
    };
    updateSubjectLineWidth();
    if (typeof ResizeObserver === 'undefined') {
      return;
    }
    const observer = new ResizeObserver(() => {
      updateSubjectLineWidth();
    });
    observer.observe(el);
    return () => {
      observer.disconnect();
    };
  });
  const displayAuthorName = $derived(
    entry.authorName.trim().length > 0 ? entry.authorName : '未知作者',
  );
</script>

<div
  id={`commit-row-${entry.oid}`}
  class={[
    'commit-row',
    isSelected && 'commit-row-selected',
    isOverflowCompactRow && 'commit-row-overflow-compact',
  ]}
  role="option"
  aria-selected={isSelected}
  data-testid="commit-list-row"
  data-virtual-index={virtualIndex}
  data-commit-oid={entry.oid}
  data-is-head={entry.isHead ? 'true' : 'false'}
  data-is-merge={isMergeCommit ? 'true' : 'false'}
  data-is-root={isRootCommit ? 'true' : 'false'}
  data-overflow-compact={isOverflowCompactRow ? 'true' : 'false'}
  data-graph-lane={resolvedGraphRow.lane}
  data-graph-node-kind={resolvedGraphRow.nodeKind}
  data-continues-below={resolvedGraphRow.continuesBelow ? 'true' : 'false'}
  style={`transform: translateY(${top}px); height: ${size}px;`}
  onmousedown={onMouseDown}
  onclick={() => onActivate(entry, virtualIndex, false, true)}
  oncontextmenu={(event) => {
    if (onContextMenu) {
      event.preventDefault();
      event.stopPropagation();
      onContextMenu(entry, virtualIndex, event);
    }
  }}
  onkeydown={onListKeyDown}
>
  <CommitGraphCell
    graphRow={resolvedGraphRow}
    rowHeight={size}
    maxLanes={effectiveMaxLanes}
    maxColumnWidth={effectiveGraphMaxColumnWidth}
  />

  <div class="commit-row-main">
    <div
      class="commit-subject-line"
      {@attach (node) => {
        subjectLineEl = node;
        return () => {
          subjectLineEl = null;
        };
      }}
    >
      {#if badges.length > 0}
        <span
          class="ref-badge-group"
          data-testid="commit-ref-badges"
          data-hidden-badge-count={badgePartition.hidden.length}
          data-group-budget-px={badgeBudget.groupBudgetPx}
          data-group-effective-max-width-px={effectiveBadgeGroupMaxWidthPx}
          style={`--commit-ref-group-budget-px: ${effectiveBadgeGroupMaxWidthPx}px; max-width: min(var(--commit-ref-group-max-width), ${effectiveBadgeGroupMaxWidthPx}px);`}
        >
          {#each badgePartition.visible as badge (`${badge.kind}:${badge.label}`)}
            <span
              class={[
                'ref-badge',
                badge.kind === 'head' && 'ref-badge-head',
                badge.kind === 'local' && 'ref-badge-local',
                badge.kind === 'remote' && 'ref-badge-remote',
                badge.kind === 'tag' && 'ref-badge-tag',
              ]}
              data-testid="commit-ref-badge"
              data-badge-kind={badge.kind}
              title={badge.raw}
            >
              {badge.label}
            </span>
          {/each}
          {#if badgePartition.hidden.length > 0 && badgePartition.overflowTitle !== null}
            <span
              class="ref-badge ref-badge-overflow"
              data-testid="commit-ref-overflow-badge"
              data-overflow-count={badgePartition.hidden.length}
              title={badgePartition.overflowTitle}
              aria-label={badgePartition.overflowTitle}
            >
              +{badgePartition.hidden.length}
            </span>
          {/if}
        </span>
      {/if}

      {#if isMergeCommit}
        <span
          class="commit-kind-tag commit-kind-merge"
          data-testid="commit-merge-badge"
          title={`合并提交（${resolvedGraphRow.parentOids.length} 个父节点）`}
        >
          Merge
        </span>
      {:else if isRootCommit}
        <span
          class="commit-kind-tag commit-kind-root"
          data-testid="commit-root-badge"
          title="根提交（无父提交）"
        >
          Root
        </span>
      {/if}

      <span class="commit-subject" data-testid="commit-row-subject" title={entry.subject}>
        {entry.subject.length > 0 ? entry.subject : '(无提交说明)'}
      </span>
    </div>

    <div class="commit-meta-line">
      <CommitAuthorAvatar authorName={entry.authorName} />
      <span
        class="commit-author"
        data-testid="commit-row-author"
        title={displayAuthorName}
      >
        {displayAuthorName}
      </span>
      <span class="meta-sep" aria-hidden="true">·</span>
      <code class="commit-short-sha" data-testid="commit-row-sha">
        {entry.shortOid}
      </code>
      <span class="meta-sep" aria-hidden="true">·</span>
      <time
        class="commit-time"
        data-testid="commit-row-time"
        datetime={formatCommitIsoTimestamp(entry.authorTimestampSec)}
      >
        {formatCommitTimestamp(entry.authorTimestampSec)}
      </time>
      {#if resolvedGraphRow.continuesBelow}
        <span
          class="commit-unresolved-pill"
          data-testid="commit-unresolved-badge"
          title={`存在 ${resolvedGraphRow.unresolvedParentOids.length} 个尚未加载的跨页父提交`}
        >
          跨页
        </span>
      {/if}
    </div>
  </div>
</div>

<style>
  .commit-row {
    --commit-row-bg: var(--bg-panel);
    position: absolute;
    top: 0;
    left: 0;
    width: 100%;
    box-sizing: border-box;
    display: flex;
    align-items: stretch;
    gap: var(--commit-row-gap);
    padding: 0 var(--commit-row-pad-right) 0 var(--commit-row-pad-left);
    background: var(--commit-row-bg);
    cursor: pointer;
    overflow: hidden;
  }

  .commit-row:hover {
    --commit-row-bg: var(--bg-surface-hover);
  }

  .commit-row-selected,
  .commit-row-selected:hover {
    --commit-row-bg: var(--bg-selected);
  }

  .commit-row-main {
    display: flex;
    flex-direction: column;
    justify-content: center;
    gap: var(--space-half);
    min-width: 0;
    flex: 1;
    padding: var(--space-half) 0;
    border-bottom: var(--space-hairline) solid var(--border-subtle);
    box-sizing: border-box;
  }

  .commit-subject-line {
    display: flex;
    align-items: center;
    gap: var(--space-1);
    min-width: 0;
    flex-shrink: 0;
  }

  /* P2-4：多位数溢出徽章（如 +128）超出基础组宽预算时，仅收紧行右内边距与标题行内间距，
     保持提交图列宽与左侧对齐不变，确保按 44px 最大标签宽核算提交标题保底 >= 96px */
  .commit-row-overflow-compact {
    padding: 0 var(--commit-row-overflow-compact-pad-right) 0
      var(--commit-row-pad-left);
  }

  .commit-row-overflow-compact .commit-subject-line {
    gap: var(--commit-subject-line-compact-gap);
  }

  .commit-subject {
    font-size: var(--font-size-sm);
    font-weight: 500;
    color: var(--text-primary);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    min-width: 0;
    flex: 1;
  }

  .commit-kind-tag {
    padding: 0 var(--space-1);
    max-width: var(--commit-kind-tag-max-width);
    border-radius: var(--radius-sm);
    font-size: var(--font-size-xs);
    font-weight: 600;
    line-height: 1.25;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
    box-sizing: border-box;
    flex-shrink: 0;
  }

  .commit-kind-merge {
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
  }

  .commit-kind-root {
    background: var(--bg-surface-hover);
    color: var(--text-secondary);
    border: var(--space-hairline) solid var(--border-subtle);
  }

  .ref-badge-group {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1);
    flex: 0 1 auto;
    min-width: 0;
    /* P2-05：将 JS 计算出的组宽预算真正绑定到 CSS max-width，与视口百分比上限共同取较小值，确保提交标题保底宽度落地 */
    max-width: min(
      var(--commit-ref-group-max-width),
      var(--commit-ref-group-budget-px, var(--commit-ref-group-max-width))
    );
    overflow: hidden;
  }

  .ref-badge {
    padding: 0 var(--space-1);
    border-radius: var(--radius-pill);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    font-weight: 600;
    line-height: 1.25;
    /* 单枚徽章受组宽 100% 共同约束并允许收缩，确保在父容器裁断前先触发自身省略号并保留 title 全名 */
    flex: 0 1 auto;
    min-width: 0;
    max-width: min(var(--commit-ref-badge-max-width), 100%);
    box-sizing: border-box;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }

  /* UI-3：溢出计数徽章（如 +10、+128）覆盖基础 .ref-badge 的截断/收缩属性，保持固有内容宽度完整可读且不压成 +… */
  .ref-badge-overflow {
    flex: 0 0 auto;
    min-width: max-content;
    max-width: none;
    padding: 0 var(--space-half);
    overflow: visible;
    text-overflow: clip;
    font-variant-numeric: tabular-nums;
    background: var(--bg-surface);
    color: var(--text-secondary);
    border: var(--space-hairline) solid var(--border-strong);
  }

  .ref-badge-head {
    background: var(--accent-primary);
    color: var(--accent-contrast);
  }

  .ref-badge-local {
    background: var(--status-success-bg);
    color: var(--status-success-text);
  }

  .ref-badge-remote {
    background: var(--bg-selected);
    color: var(--text-primary);
    border: var(--space-hairline) solid var(--border-strong);
  }

  .ref-badge-tag {
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
  }

  .commit-meta-line {
    display: flex;
    align-items: center;
    gap: var(--space-1);
    min-height: var(--commit-avatar-size);
    font-size: var(--font-size-xs);
    line-height: 1.25;
    color: var(--text-muted);
    min-width: 0;
    flex-shrink: 0;
    overflow: hidden;
  }

  .commit-author {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    max-width: var(--commit-author-max-width);
    min-width: 0;
    color: var(--text-secondary);
  }

  .commit-short-sha {
    font-family: var(--font-mono);
    color: var(--text-secondary);
    flex-shrink: 0;
  }

  .commit-time {
    font-family: var(--font-mono);
    white-space: nowrap;
    flex-shrink: 0;
  }

  .commit-unresolved-pill {
    margin-left: auto;
    padding: 0 var(--space-1);
    border-radius: var(--radius-sm);
    border: var(--space-hairline) dashed var(--border-strong);
    background: var(--bg-surface);
    color: var(--text-muted);
    font-size: var(--font-size-xs);
    line-height: 1.2;
    white-space: nowrap;
    flex-shrink: 0;
  }

  .meta-sep {
    color: var(--border-strong);
    flex-shrink: 0;
  }
</style>
