<script lang="ts">
  // 侧边栏分区标题按钮：保留原 treeitem DOM 与无障碍分组语义，折叠且包含当前 HEAD/分离头时提供直观提示
  import type { SidebarVisibleNode } from '$stores/focus.svelte';
  import type { SidebarSectionEntry } from './sidebar-types';

  let {
    entry,
    effectiveFocusedId,
    onHeaderClick,
    onHeaderFocus,
  }: {
    entry: SidebarSectionEntry;
    effectiveFocusedId: string | null;
    onHeaderClick: (header: SidebarVisibleNode) => void;
    onHeaderFocus: (header: SidebarVisibleNode) => void;
  } = $props();

  const header = $derived(entry.header);
  const showCollapsedHeadBadge = $derived<boolean>(
    header !== undefined && !header.expanded && entry.containsHead,
  );
  const headerAriaLabel = $derived.by<string>(() => {
    if (!header) {
      return entry.ariaLabel;
    }
    const parts = [entry.ariaLabel];
    if (entry.sectionId !== 'workspace' && entry.displayCount > 0) {
      parts.push(`${entry.displayCount} 项`);
    }
    parts.push(header.expanded ? '已展开' : '已折叠');
    if (showCollapsedHeadBadge) {
      parts.push(entry.containsDetachedHead ? '包含当前分离头 HEAD' : '包含当前 HEAD 分支');
    }
    return parts.join('，');
  });
</script>

{#if header}
<button
  type="button"
  class="sidebar-section-header"
  role="treeitem"
  aria-level={1}
  aria-expanded={header.expanded}
  aria-selected={false}
  aria-label={headerAriaLabel}
  data-node-id={header.id}
  data-node-kind="section"
  data-section-role={entry.sectionId === 'branches' ? 'local' : entry.sectionId}
  data-contains-head={entry.containsHead ? 'true' : undefined}
  data-planned-wave={header.plannedWave}
  data-testid={`sidebar-section-toggle-${entry.sectionId}`}
  title={headerAriaLabel}
  tabindex={!header.disabled && effectiveFocusedId === header.id ? 0 : -1}
  onclick={() => {
    if (header) {
      onHeaderClick(header);
    }
  }}
  onfocus={() => {
    if (header && !header.disabled) {
      onHeaderFocus(header);
    }
  }}
>
  <svg
    class={['chevron-icon', header.expanded && 'chevron-icon-expanded']}
    width="12"
    height="12"
    viewBox="0 0 16 16"
    fill="none"
    stroke="currentColor"
    stroke-width="1.6"
    stroke-linecap="round"
    stroke-linejoin="round"
    aria-hidden="true"
  >
    <path d="M6 4l4 4-4 4" />
  </svg>
  <span class="sidebar-section-title">{entry.title}</span>
  {#if showCollapsedHeadBadge}
    <span
      class={[
        'section-head-badge',
        entry.containsDetachedHead && 'section-head-badge-detached',
      ]}
      data-testid={`sidebar-section-head-indicator-${entry.sectionId}`}
      title={entry.containsDetachedHead
        ? '当前处于分离头状态（Detached HEAD）'
        : '此折叠分区包含当前 HEAD 分支'}
    >
      {entry.containsDetachedHead ? '分离头' : 'HEAD'}
    </span>
  {/if}
  {#if entry.sectionId !== 'workspace' && entry.displayCount > 0}
    <span class="section-count" data-testid={`sidebar-section-count-${entry.sectionId}`}>
      {entry.displayCount}
    </span>
  {/if}
</button>
{/if}

<style>
  .sidebar-section-header {
    display: flex;
    align-items: center;
    gap: var(--sidebar-row-inner-gap);
    width: 100%;
    min-width: 0;
    padding: var(--space-1) var(--sidebar-row-pad-end) var(--space-1) var(--space-1);
    border: none;
    border-radius: var(--radius-sm);
    background: transparent;
    color: var(--text-muted);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    font-weight: 600;
    letter-spacing: var(--letter-spacing-heading);
    text-align: left;
    cursor: pointer;
    box-sizing: border-box;
  }

  .sidebar-section-header:hover {
    background: var(--bg-surface-hover);
    color: var(--text-secondary);
  }

  .sidebar-section-header:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .sidebar-section-title {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .section-head-badge {
    flex-shrink: 0;
    padding: 0 var(--space-1);
    border: var(--space-hairline) solid var(--sidebar-head-border);
    border-radius: var(--radius-sm);
    background: var(--sidebar-head-bg);
    color: var(--sidebar-head-text);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    font-weight: 600;
    letter-spacing: normal;
    white-space: nowrap;
  }

  .section-head-badge-detached {
    border-color: var(--sidebar-detached-border);
    background: var(--sidebar-detached-bg);
    color: var(--sidebar-detached-text);
    font-family: var(--font-sans);
  }

  .section-count {
    flex-shrink: 0;
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    color: var(--text-muted);
  }

  .chevron-icon {
    flex-shrink: 0;
    transition: transform 120ms ease;
  }

  .chevron-icon-expanded {
    transform: rotate(90deg);
  }
</style>
