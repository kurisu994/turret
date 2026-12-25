<script lang="ts">
  // 侧边栏分区标题按钮：保留原 treeitem DOM、图标/计数与 scoped 样式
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
</script>

{#if header}
<button
  type="button"
  class="sidebar-section-header"
  role="treeitem"
  aria-level={1}
  aria-expanded={header.expanded}
  aria-selected={false}
  data-node-id={header.id}
  data-node-kind="section"
  data-planned-wave={header.plannedWave}
  data-testid={`sidebar-section-toggle-${entry.sectionId}`}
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
  {#if entry.sectionId !== 'workspace' && (header.badgeCount ?? 0) > 0}
    <span class="section-count">{header.badgeCount}</span>
  {/if}
</button>
{/if}

<style>
  .sidebar-section-header {
    display: flex;
    align-items: center;
    gap: var(--space-1);
    width: 100%;
    padding: var(--space-1);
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

  .section-count {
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
