<script lang="ts">
  // 提交历史单行：保留原虚拟定位 DOM、合并/根提交/ref 徽标与 scoped 样式
  import type { CommitSummaryEntry, RefTreeSnapshot } from '$lib/ipc_m11';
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
  const isMergeCommit = $derived(entry.isMerge || entry.parentOids.length >= 2);
  const isRootCommit = $derived(entry.isRoot || entry.parentOids.length === 0);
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
  style={`transform: translateY(${top}px); height: ${size}px;`}
  onmousedown={onMouseDown}
  onclick={() => onActivate(entry, virtualIndex, false, true)}
  onkeydown={onListKeyDown}
>
  <div class="commit-row-main">
    <div class="commit-subject-line">
      {#if isMergeCommit}
        <span
          class="commit-kind-tag commit-kind-merge"
          data-testid="commit-merge-badge"
          title={`合并提交（${entry.parentOids.length} 个父节点）`}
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

      <span class="commit-subject" data-testid="commit-row-subject" title={entry.subject}>
        {entry.subject.length > 0 ? entry.subject : '(无提交说明)'}
      </span>
    </div>

    <div class="commit-meta-line">
      <span
        class="commit-author"
        data-testid="commit-row-author"
        title={entry.authorEmail ? `${entry.authorName} <${entry.authorEmail}>` : entry.authorName}
      >
        {entry.authorName}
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
    </div>
  </div>
</div>

<style>
  .commit-row {
    position: absolute;
    top: 0;
    left: 0;
    width: 100%;
    box-sizing: border-box;
    display: flex;
    align-items: center;
    padding: var(--space-1) var(--space-3);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
    background: var(--bg-panel);
    cursor: pointer;
  }

  .commit-row:hover {
    background: var(--bg-surface-hover);
  }

  .commit-row-selected,
  .commit-row-selected:hover {
    background: var(--bg-selected);
  }

  .commit-row-main {
    display: flex;
    flex-direction: column;
    gap: var(--space-half);
    min-width: 0;
    width: 100%;
  }

  .commit-subject-line {
    display: flex;
    align-items: center;
    gap: var(--space-1);
    min-width: 0;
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
    max-width: 45%;
    overflow: hidden;
  }

  .ref-badge {
    padding: 0 var(--space-1);
    border-radius: var(--radius-pill);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    font-weight: 600;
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
    font-size: var(--font-size-xs);
    color: var(--text-muted);
    min-width: 0;
  }

  .commit-author {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    max-width: 45%;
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

  .meta-sep {
    color: var(--border-strong);
    flex-shrink: 0;
  }
</style>
