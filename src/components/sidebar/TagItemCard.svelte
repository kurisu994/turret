<script lang="ts">
  // 侧边栏单条标签卡片（12E.2）：展示轻量/附注、非 UTF-8 只读标识、签名徽标、目标短 SHA/类型、打标人/时间与附注摘要
  import type { TagEntry } from '$lib/ipc';
  import {
    formatTagKindLabel,
    formatTagSignatureBadge,
    formatTagTimestamp,
    getReadOnlyTagReason,
    isTagEntryReadOnly,
  } from './tags-model';

  interface TagItemCardProps {
    tag: TagEntry;
    selected: boolean;
    onClick: (tag: TagEntry) => void;
    onDoubleClick: (tag: TagEntry) => void;
    onOpenMenu: (tag: TagEntry, clientX: number, clientY: number) => void;
  }

  let {
    tag,
    selected,
    onClick,
    onDoubleClick,
    onOpenMenu,
  }: TagItemCardProps = $props();

  const readOnly = $derived(isTagEntryReadOnly(tag));
  const readOnlyReason = $derived(readOnly ? getReadOnlyTagReason(tag) : null);
  const sigBadge = $derived(formatTagSignatureBadge(tag.signatureStatus));
  const formattedTime = $derived(formatTagTimestamp(tag.taggerTimestampMs));

  function handleContextMenu(event: MouseEvent): void {
    event.preventDefault();
    event.stopPropagation();
    onOpenMenu(
      tag,
      typeof event.clientX === 'number' ? event.clientX : 0,
      typeof event.clientY === 'number' ? event.clientY : 0,
    );
  }
</script>

<li
  class={[
    'tag-card',
    selected && 'tag-card-selected',
    readOnly && 'tag-card-readonly',
  ]}
  data-testid={`tag-item-${tag.name}`}
  data-tag-name={tag.name}
  data-tag-kind={tag.kind}
  data-tag-readonly={readOnly ? 'true' : 'false'}
  oncontextmenu={handleContextMenu}
>
  <div class="tag-card-top">
    <button
      type="button"
      class="tag-main-btn"
      data-testid={`tags-tree-tag-${tag.name}`}
      aria-current={selected ? 'true' : undefined}
      aria-disabled={readOnly ? 'true' : undefined}
      title={readOnlyReason ??
        `${tag.name}（${formatTagKindLabel(tag.kind)}，目标 ${tag.targetOid.slice(0, 12)}）— 单击查看历史，双击检出`}
      onclick={() => onClick(tag)}
      ondblclick={() => onDoubleClick(tag)}
    >
      <span class="tag-name">{tag.name}</span>
      <span
        class={[
          'tag-badge',
          tag.kind === 'Annotated'
            ? 'tag-badge-annotated'
            : 'tag-badge-lightweight',
        ]}
        data-testid={`tag-kind-badge-${tag.name}`}
      >
        {formatTagKindLabel(tag.kind)}
      </span>
      {#if readOnly}
        <span
          class="tag-badge tag-badge-readonly"
          data-testid={`tag-readonly-badge-${tag.name}`}
          title={readOnlyReason ?? '仅只读/不可写'}
        >
          仅只读/不可写
        </span>
      {/if}
      {#if sigBadge.showBadge}
        <span
          class={`tag-badge tag-badge-sig-${sigBadge.tone}`}
          data-testid={`tag-sig-badge-${tag.name}`}
          title={tag.signatureDetail ?? sigBadge.label}
        >
          {sigBadge.label}
        </span>
      {/if}
    </button>

    <button
      type="button"
      class="tag-menu-btn"
      data-testid={`tag-menu-btn-${tag.name}`}
      aria-haspopup="menu"
      aria-label={`标签 ${tag.name} 更多操作`}
      title={readOnlyReason ?? '标签操作菜单'}
      onclick={(event) => {
        event.stopPropagation();
        const rect = event.currentTarget.getBoundingClientRect?.();
        onOpenMenu(
          tag,
          rect ? rect.left : 0,
          rect ? rect.bottom + 4 : 0,
        );
      }}
    >
      ···
    </button>
  </div>

  <div class="tag-card-meta">
    <code class="tag-sha" data-testid={`tag-target-sha-${tag.name}`}>
      {tag.targetOid.slice(0, 7)}
    </code>
    {#if tag.targetType && tag.targetType !== 'commit'}
      <span class="tag-target-type">({tag.targetType})</span>
    {/if}
    {#if tag.taggerName}
      <span class="tag-tagger" title={tag.taggerEmail ?? tag.taggerName}>
        {tag.taggerName}
      </span>
    {/if}
    {#if formattedTime}
      <span class="tag-time">{formattedTime}</span>
    {/if}
  </div>

  {#if tag.subject}
    <p
      class="tag-subject"
      data-testid={`tag-subject-${tag.name}`}
      title={tag.message ?? tag.subject}
    >
      {tag.subject}
    </p>
  {/if}
</li>

<style>
  .tag-card {
    display: flex;
    flex-direction: column;
    gap: var(--space-half);
    padding: var(--space-1) var(--space-1-5);
    border: var(--space-hairline) solid transparent;
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    min-width: 0;
  }

  .tag-card:hover {
    background: var(--bg-surface-hover);
  }

  .tag-card-selected {
    background: var(--bg-selected);
    border-color: var(--sidebar-selected-border);
  }

  .tag-card-readonly {
    border-color: var(--branch-notice-warning-border);
    opacity: 0.9;
  }

  .tag-card-top {
    display: flex;
    align-items: center;
    gap: var(--space-1);
    min-width: 0;
  }

  .tag-main-btn {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-1);
    padding: 0;
    border: none;
    background: transparent;
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-sm);
    text-align: left;
    cursor: pointer;
  }

  .tag-card-readonly .tag-main-btn {
    cursor: default;
  }

  .tag-main-btn:focus-visible,
  .tag-menu-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .tag-name {
    font-weight: 600;
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    max-width: 100%;
  }

  .tag-badge {
    flex-shrink: 0;
    padding: 0 var(--space-1);
    border-radius: var(--radius-sm);
    font-size: var(--font-size-xs);
    font-weight: 500;
    white-space: nowrap;
  }

  .tag-badge-lightweight {
    background: var(--bg-segment);
    color: var(--text-secondary);
  }

  .tag-badge-annotated {
    background: var(--bg-selected);
    color: var(--accent-primary);
  }

  .tag-badge-readonly {
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
    font-weight: 600;
  }

  .tag-badge-sig-success {
    background: var(--status-success-bg);
    color: var(--status-success-text);
  }

  .tag-badge-sig-warning {
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
  }

  .tag-badge-sig-error {
    background: var(--status-error-bg);
    color: var(--status-error-text);
  }

  .tag-badge-sig-neutral {
    background: var(--bg-segment);
    color: var(--text-muted);
  }

  .tag-menu-btn {
    flex-shrink: 0;
    padding: 0 var(--space-1);
    min-height: 18px;
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-panel);
    color: var(--text-secondary);
    font-size: var(--font-size-xs);
    cursor: pointer;
  }

  .tag-menu-btn:hover {
    background: var(--bg-surface-hover);
    color: var(--text-primary);
  }

  .tag-card-meta {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-1);
    font-size: var(--font-size-xs);
    color: var(--text-muted);
    font-variant-numeric: tabular-nums;
  }

  .tag-sha {
    font-family: var(--font-mono);
    color: var(--text-secondary);
  }

  .tag-target-type {
    font-family: var(--font-mono);
  }

  .tag-tagger {
    max-width: 110px;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .tag-subject {
    margin: 0;
    font-size: var(--font-size-xs);
    color: var(--text-secondary);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
</style>
