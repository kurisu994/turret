<script lang="ts">
  // 提交历史单行：左侧精确对齐行高的 SVG 提交图 + 右侧引用徽标、标题、本地确定性头像、作者、短 SHA 与日期
  import type { CommitSummaryEntry, RefTreeSnapshot } from '$lib/ipc_m11';
  import CommitAuthorAvatar from './CommitAuthorAvatar.svelte';
  import CommitGraphCell from './CommitGraphCell.svelte';
  import {
    computeCommitGraphLayout,
    type CommitGraphRow,
  } from './commit-graph-layout';
  import {
    formatCommitIsoTimestamp,
    formatCommitTimestamp,
    normalizeCommitOid,
    parseCommitRefBadges,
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
    onMouseDown,
    onActivate,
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
    onMouseDown: (event: MouseEvent) => void;
    onActivate: (
      entry: CommitSummaryEntry,
      index: number,
      reveal: boolean,
      ensureFocus?: boolean,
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
  const displayAuthorName = $derived(
    entry.authorName.trim().length > 0 ? entry.authorName : '未知作者',
  );
</script>

<div
  id={`commit-row-${entry.oid}`}
  class={['commit-row', isSelected && 'commit-row-selected']}
  role="option"
  aria-selected={isSelected}
  data-testid="commit-list-row"
  data-virtual-index={virtualIndex}
  data-commit-oid={entry.oid}
  data-is-head={entry.isHead ? 'true' : 'false'}
  data-is-merge={isMergeCommit ? 'true' : 'false'}
  data-is-root={isRootCommit ? 'true' : 'false'}
  data-graph-lane={resolvedGraphRow.lane}
  data-graph-node-kind={resolvedGraphRow.nodeKind}
  data-continues-below={resolvedGraphRow.continuesBelow ? 'true' : 'false'}
  style={`transform: translateY(${top}px); height: ${size}px;`}
  onmousedown={onMouseDown}
  onclick={() => onActivate(entry, virtualIndex, false, true)}
  onkeydown={onListKeyDown}
>
  <CommitGraphCell
    graphRow={resolvedGraphRow}
    rowHeight={size}
    maxLanes={effectiveMaxLanes}
    maxColumnWidth={graphMaxColumnWidth}
  />

  <div class="commit-row-main">
    <div class="commit-subject-line">
      {#if badges.length > 0}
        <span class="ref-badge-group" data-testid="commit-ref-badges">
          {#each badges as badge (`${badge.kind}:${badge.label}`)}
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
    border-radius: var(--radius-sm);
    font-size: var(--font-size-xs);
    font-weight: 600;
    line-height: 1.25;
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
    flex-shrink: 0;
    max-width: var(--commit-ref-group-max-width);
    overflow: hidden;
  }

  .ref-badge {
    padding: 0 var(--space-1);
    border-radius: var(--radius-pill);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    font-weight: 600;
    line-height: 1.25;
    max-width: var(--commit-ref-badge-max-width);
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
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
