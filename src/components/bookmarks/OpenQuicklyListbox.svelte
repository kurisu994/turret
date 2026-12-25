<script lang="ts">
  // Open Quickly 匹配候选列表子组件：直接渲染 role="listbox" 容器，承载加载态、空态、候选高亮与窗口徽标
  import type { OpenQuicklyCandidate } from './OpenQuickly.types';

  interface OpenQuicklyListboxProps {
    listboxId: string;
    idPrefix: string;
    candidates: readonly OpenQuicklyCandidate[];
    clampedActiveIndex: number;
    loadingList: boolean;
    submitting: boolean;
    onHoverOption: (index: number) => void;
    onOptionKeyDown: (event: KeyboardEvent) => void;
    onSelectCandidate: (candidate: OpenQuicklyCandidate) => void;
  }

  let {
    listboxId,
    idPrefix,
    candidates,
    clampedActiveIndex,
    loadingList,
    submitting,
    onHoverOption,
    onOptionKeyDown,
    onSelectCandidate,
  }: OpenQuicklyListboxProps = $props();
</script>

<div
  id={listboxId}
  class="oq-listbox"
  role="listbox"
  aria-label="匹配仓库列表"
  data-testid="open-quickly-listbox"
>
  {#if loadingList && candidates.length === 0}
    <p class="oq-empty" data-testid="open-quickly-loading">
      正在加载书签与最近仓库…
    </p>
  {:else if candidates.length === 0}
    <p class="oq-empty" data-testid="open-quickly-empty">
      暂无可选仓库；可直接输入本地 Git 仓库路径并按 Enter 打开。
    </p>
  {:else}
    {#each candidates as candidate, index (candidate.id)}
      <button
        type="button"
        id={`${idPrefix}-option-${index}`}
        class={['oq-option', index === clampedActiveIndex && 'oq-option-active']}
        role="option"
        aria-selected={index === clampedActiveIndex}
        data-testid={`open-quickly-option-${index}`}
        data-candidate-id={candidate.id}
        data-candidate-kind={candidate.kind}
        data-open={candidate.isOpen ? 'true' : 'false'}
        disabled={submitting}
        onmouseenter={() => onHoverOption(index)}
        onkeydown={onOptionKeyDown}
        onclick={() => onSelectCandidate(candidate)}
      >
        <span class="oq-option-main">
          <span class="oq-option-top">
            <span class="oq-option-title">{candidate.title}</span>
            <span class="oq-kind-tag">
              {candidate.kind === 'bookmark'
                ? '书签'
                : candidate.kind === 'recent'
                  ? '最近'
                  : '直接打开路径'}
            </span>
            {#if candidate.folderName}
              <span class="oq-folder-tag">{candidate.folderName}</span>
            {/if}
            {#if candidate.isOpen}
              <span
                class="oq-open-badge"
                data-testid="open-quickly-focused-badge"
                title={candidate.openWindowLabel
                  ? `已在窗口 ${candidate.openWindowLabel} 打开，选择后直接聚焦原窗`
                  : '已在窗口中打开，选择后直接聚焦原窗'}
              >
                已打开 · 聚焦窗口
              </span>
            {/if}
          </span>
          <span class="oq-option-path" title={candidate.worktreePath}>
            {candidate.worktreePath}
          </span>
        </span>

        <span class="oq-option-meta">
          {#if candidate.branchLabel}
            <span class="oq-branch-badge">{candidate.branchLabel}</span>
          {/if}
          {#if candidate.ahead > 0}
            <span class="oq-delta-ahead">↑{candidate.ahead}</span>
          {/if}
          {#if candidate.behind > 0}
            <span class="oq-delta-behind">↓{candidate.behind}</span>
          {/if}
          {#if candidate.dirty}
            <span class="oq-dirty-badge">未提交</span>
          {/if}
        </span>
      </button>
    {/each}
  {/if}
</div>

<style>
  .oq-listbox {
    display: flex;
    flex-direction: column;
    overflow-y: auto;
    padding: var(--space-1);
    gap: var(--space-half);
  }

  .oq-empty {
    margin: 0;
    padding: var(--space-3);
    text-align: center;
    font-size: var(--font-size-xs);
    color: var(--text-muted);
  }

  .oq-option {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    width: 100%;
    padding: var(--space-2);
    border: var(--space-hairline) solid transparent;
    border-radius: var(--radius-sm);
    background: transparent;
    color: var(--text-primary);
    text-align: left;
    cursor: pointer;
  }

  .oq-option:hover:not(:disabled) {
    background: var(--bg-surface-hover);
  }

  .oq-option-active {
    background: var(--bg-selected);
    border-color: var(--accent-primary);
  }

  .oq-option:disabled {
    opacity: 0.55;
    cursor: wait;
  }

  .oq-option-main {
    display: flex;
    flex-direction: column;
    gap: var(--space-half);
    flex: 1;
    min-width: 0;
  }

  .oq-option-top {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-1);
  }

  .oq-option-title {
    font-size: var(--font-size-sm);
    font-weight: 600;
    color: var(--text-primary);
  }

  .oq-kind-tag,
  .oq-folder-tag,
  .oq-branch-badge,
  .oq-open-badge,
  .oq-dirty-badge {
    display: inline-flex;
    align-items: center;
    padding: var(--space-hairline) var(--space-1);
    border-radius: var(--radius-pill);
    font-size: var(--font-size-xs);
    white-space: nowrap;
  }

  .oq-kind-tag {
    background: var(--bg-surface);
    color: var(--text-muted);
    border: var(--space-hairline) solid var(--border-subtle);
  }

  .oq-folder-tag {
    background: var(--bg-surface);
    color: var(--text-secondary);
  }

  .oq-open-badge {
    background: var(--status-success-bg);
    color: var(--status-success-text);
    font-weight: 600;
  }

  .oq-branch-badge {
    background: var(--bg-surface);
    border: var(--space-hairline) solid var(--border-subtle);
    color: var(--text-secondary);
    font-family: var(--font-mono);
  }

  .oq-dirty-badge {
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
  }

  .oq-option-path {
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    color: var(--text-muted);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .oq-option-meta {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1);
    flex-shrink: 0;
    font-size: var(--font-size-xs);
  }

  .oq-delta-ahead {
    font-family: var(--font-mono);
    color: var(--diff-add-text);
    font-weight: 600;
  }

  .oq-delta-behind {
    font-family: var(--font-mono);
    color: var(--diff-del-text);
    font-weight: 600;
  }
</style>
