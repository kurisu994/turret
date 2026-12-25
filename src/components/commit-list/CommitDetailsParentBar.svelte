<script lang="ts">
  // 提交父节点对比基准条：复用呈现 0 父根提交、1 父普通提交与多父合并提交切换，适配常规与 900px 窄窗
  import type { CommitParentSummary } from '$lib/ipc_m11';
  import type { CommitParentMode } from './commit-details-types';
  import { normalizeCommitOid } from './commit-list-refs';

  let {
    mode,
    parents,
    selectedParentOid = null,
    label = '对比父节点',
    isLoading = false,
    embeddedInStatePanel = false,
    onSelectParent,
  }: {
    mode: CommitParentMode;
    parents: readonly CommitParentSummary[];
    selectedParentOid?: string | null;
    label?: string;
    isLoading?: boolean;
    embeddedInStatePanel?: boolean;
    onSelectParent: (nextParentOid: string) => void;
  } = $props();

  const singleParent = $derived<CommitParentSummary | null>(
    mode === 'single' ? (parents[0] ?? null) : null,
  );

  const parentOptions = $derived(
    parents.map((parent, idx) => ({
      parent,
      idx,
      isSelected:
        selectedParentOid !== null &&
        normalizeCommitOid(parent.oid) === normalizeCommitOid(selectedParentOid),
    })),
  );
</script>

<section
  class={[
    'parent-selector-bar',
    embeddedInStatePanel ? 'parent-selector-bar-state' : 'parent-selector-bar-header',
  ]}
  data-testid="commit-parent-selector"
  data-parent-mode={mode}
  aria-label="父节点对比基准"
>
  <span class="parent-bar-label">{label}</span>

  {#if mode === 'root'}
    <span
      class="parent-chip parent-chip-root"
      data-testid="commit-root-parent-label"
    >
      根提交（相对空树）
    </span>
  {:else if mode === 'single' && singleParent !== null}
    <span
      class="parent-chip"
      data-testid="commit-single-parent-label"
      data-parent-oid={singleParent.oid}
      title={singleParent.subject ? `${singleParent.oid} · ${singleParent.subject}` : singleParent.oid}
    >
      <code class="parent-sha">{singleParent.shortOid}</code>
      {#if singleParent.subject}
        <span class="parent-subject">{singleParent.subject}</span>
      {/if}
    </span>
  {:else}
    <div
      class="parent-selector-group"
      role="group"
      aria-label="选择合并提交对比父节点"
      data-testid="commit-parent-selector-group"
    >
      {#each parentOptions as option (option.parent.oid)}
        <button
          type="button"
          class={['parent-btn', option.isSelected && 'parent-btn-active']}
          data-testid={`commit-parent-option-${option.idx}`}
          data-parent-oid={option.parent.oid}
          aria-pressed={option.isSelected}
          title={option.parent.subject ? `P${option.idx + 1} ${option.parent.shortOid} · ${option.parent.subject}` : `P${option.idx + 1} ${option.parent.oid}`}
          onclick={() => onSelectParent(option.parent.oid)}
        >
          <span class="parent-index">P{option.idx + 1}</span>
          <code class="parent-sha">{option.parent.shortOid}</code>
          {#if option.parent.subject}
            <span class="parent-subject">{option.parent.subject}</span>
          {/if}
        </button>
      {/each}
    </div>
  {/if}

  {#if isLoading}
    <span class="inline-status" data-testid="commit-parent-loading" role="status">
      切换父节点中...
    </span>
  {/if}
</section>

<style>
  .parent-selector-bar {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-1-5) var(--space-2);
    min-width: 0;
  }

  .parent-selector-bar-header {
    padding-top: var(--details-section-gap);
    border-top: var(--space-hairline) solid var(--details-divider-color);
  }

  .parent-selector-bar-state {
    margin-top: var(--space-2);
    padding-top: var(--space-2);
    border-top: var(--space-hairline) solid var(--details-divider-color);
  }

  .parent-bar-label {
    font-size: var(--font-size-xs);
    font-weight: 600;
    color: var(--text-muted);
    white-space: nowrap;
  }

  .parent-chip {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1-5);
    padding: var(--space-half) var(--space-2);
    border-radius: var(--radius-sm);
    background: var(--bg-segment);
    font-size: var(--font-size-xs);
    color: var(--text-primary);
    max-width: 100%;
    min-width: 0;
  }

  .parent-chip-root {
    color: var(--text-secondary);
    font-weight: 500;
  }

  .parent-selector-group {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-1);
    min-width: 0;
    max-width: 100%;
  }

  .parent-btn {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1);
    padding: var(--space-half) var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-panel);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    cursor: pointer;
    max-width: 100%;
    min-width: 0;
  }

  .parent-btn:hover {
    background: var(--bg-surface-hover);
    border-color: var(--border-strong);
  }

  .parent-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .parent-btn-active {
    background: var(--accent-primary);
    border-color: var(--accent-primary);
    color: var(--accent-contrast);
    font-weight: 600;
  }

  .parent-btn-active:hover {
    background: var(--accent-primary);
    border-color: var(--accent-primary);
    color: var(--accent-contrast);
  }

  .parent-btn-active .parent-sha,
  .parent-btn-active .parent-subject {
    color: var(--accent-contrast);
  }

  .parent-index {
    font-weight: 600;
    flex-shrink: 0;
  }

  .parent-sha {
    font-family: var(--font-mono);
    color: var(--text-secondary);
    flex-shrink: 0;
  }

  .parent-subject {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    max-width: var(--details-parent-subject-max-width);
    min-width: 0;
  }

  .inline-status {
    font-size: var(--font-size-xs);
    color: var(--text-muted);
  }
</style>
