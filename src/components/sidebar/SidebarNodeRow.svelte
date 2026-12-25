<script lang="ts">
  // 侧边栏普通树节点行：保留原按钮 DOM、图标/徽标/缩进与 scoped 样式，事件交由父级处理
  import type { SidebarVisibleNode } from '$stores/focus.svelte';
  import { getSidebarDisabledTitle, getSidebarNodeTestId } from './sidebar-model';

  let {
    node,
    activeSelectedId,
    effectiveFocusedId,
    workingCopyChangeCount,
    onActivate,
    onFocus,
  }: {
    node: SidebarVisibleNode;
    activeSelectedId: string | null;
    effectiveFocusedId: string | null;
    workingCopyChangeCount: number;
    onActivate: (node: SidebarVisibleNode) => void;
    onFocus: (node: SidebarVisibleNode) => void;
  } = $props();

  function handleItemClick(target: SidebarVisibleNode): void {
    onActivate(target);
  }
</script>

  <button
    type="button"
    class={[
      'sidebar-row',
      !node.disabled && activeSelectedId === node.id && 'sidebar-row-selected',
      node.kind === 'branch_folder' && 'sidebar-row-folder',
      node.isHead && 'sidebar-row-head',
      node.disabled && 'sidebar-row-disabled',
    ]}
    style={`--tree-depth: ${node.depth}`}
    role="treeitem"
    disabled={node.disabled}
    aria-disabled={node.disabled ? 'true' : undefined}
    aria-level={node.depth + 2}
    aria-selected={!node.disabled && activeSelectedId === node.id}
    aria-current={!node.disabled &&
    node.kind === 'workspace' &&
    activeSelectedId === node.id
      ? 'page'
      : undefined}
    aria-expanded={node.expandable ? node.expanded : undefined}
    data-node-id={node.id}
    data-node-kind={node.kind}
    data-full-name={node.fullName}
    data-disabled={node.disabled ? 'true' : undefined}
    data-planned-wave={node.plannedWave}
    data-head={node.isHead ? 'true' : undefined}
    data-change-count={node.id === 'workspace:working_copy'
      ? workingCopyChangeCount
      : undefined}
    data-testid={getSidebarNodeTestId(node)}
    title={getSidebarDisabledTitle(node)}
    tabindex={!node.disabled && effectiveFocusedId === node.id ? 0 : -1}
    onclick={() => handleItemClick(node)}
    onfocus={() => onFocus(node)}
  >
    <span class="row-prefix">
      {#if node.expandable}
        <svg
          class={['chevron-icon', node.expanded && 'chevron-icon-expanded']}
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
      {:else}
        <span class="chevron-spacer" aria-hidden="true"></span>
      {/if}

      {#if node.id === 'workspace:working_copy'}
        <svg
          class="node-icon"
          width="13"
          height="13"
          viewBox="0 0 16 16"
          fill="none"
          stroke="currentColor"
          stroke-width="1.4"
          stroke-linecap="round"
          stroke-linejoin="round"
          aria-hidden="true"
        >
          <path d="M4 2.5h5.5L12.5 5.5v8H4z" />
          <path d="M9.5 2.5v3h3" />
        </svg>
      {:else if node.id === 'workspace:history'}
        <svg
          class="node-icon"
          width="13"
          height="13"
          viewBox="0 0 16 16"
          fill="none"
          stroke="currentColor"
          stroke-width="1.4"
          stroke-linecap="round"
          stroke-linejoin="round"
          aria-hidden="true"
        >
          <circle cx="8" cy="8" r="5.5" />
          <path d="M8 5v3.2l2.2 1.3" />
        </svg>
      {:else if node.id === 'workspace:stashes'}
        <svg
          class="node-icon"
          width="13"
          height="13"
          viewBox="0 0 16 16"
          fill="none"
          stroke="currentColor"
          stroke-width="1.4"
          stroke-linecap="round"
          stroke-linejoin="round"
          aria-hidden="true"
        >
          <rect x="2.5" y="3.5" width="11" height="3" rx="0.8" />
          <path d="M3.5 6.5v6h9v-6" />
          <path d="M6.5 9.2h3" />
        </svg>
      {:else if node.kind === 'branch_folder'}
        <svg
          class="node-icon"
          width="13"
          height="13"
          viewBox="0 0 16 16"
          fill="none"
          stroke="currentColor"
          stroke-width="1.4"
          stroke-linecap="round"
          stroke-linejoin="round"
          aria-hidden="true"
        >
          <path d="M2.5 4.5h4l1.2 1.5h5.8v6.5h-11z" />
        </svg>
      {:else if node.kind === 'branch' || node.kind === 'remote_branch'}
        <svg
          class="node-icon"
          width="13"
          height="13"
          viewBox="0 0 16 16"
          fill="none"
          stroke="currentColor"
          stroke-width="1.4"
          stroke-linecap="round"
          stroke-linejoin="round"
          aria-hidden="true"
        >
          <circle cx="5" cy="4" r="1.5" />
          <circle cx="5" cy="12" r="1.5" />
          <circle cx="11" cy="6.5" r="1.5" />
          <path d="M5 5.5v5" />
          <path d="M5 10.5c0-2 6-1.5 6-2.5" />
        </svg>
      {:else if node.kind === 'remote'}
        <svg
          class="node-icon"
          width="13"
          height="13"
          viewBox="0 0 16 16"
          fill="none"
          stroke="currentColor"
          stroke-width="1.4"
          stroke-linecap="round"
          stroke-linejoin="round"
          aria-hidden="true"
        >
          <circle cx="8" cy="8" r="5.5" />
          <path d="M2.5 8h11" />
          <path d="M8 2.5c1.7 1.6 1.7 9.4 0 11" />
          <path d="M8 2.5c-1.7 1.6-1.7 9.4 0 11" />
        </svg>
      {:else if node.kind === 'submodule' || node.kind === 'placeholder'}
        <svg
          class="node-icon"
          width="13"
          height="13"
          viewBox="0 0 16 16"
          fill="none"
          stroke="currentColor"
          stroke-width="1.4"
          stroke-linecap="round"
          stroke-linejoin="round"
          aria-hidden="true"
        >
          <path d="M8 2.5l4.8 2.7v5.6L8 13.5l-4.8-2.7V5.2z" />
          <path d="M8 8v5.5" />
          <path d="M3.2 5.2L8 8l4.8-2.8" />
        </svg>
      {:else}
        <svg
          class="node-icon"
          width="13"
          height="13"
          viewBox="0 0 16 16"
          fill="none"
          stroke="currentColor"
          stroke-width="1.4"
          stroke-linecap="round"
          stroke-linejoin="round"
          aria-hidden="true"
        >
          <path d="M3 3h4.5l5.5 5.5-4.5 4.5L3 7.5z" />
          <circle cx="5.7" cy="5.7" r="0.8" fill="currentColor" />
        </svg>
      {/if}
    </span>

    <span class="row-label" title={node.fullName}>{node.label}</span>

    <span class="row-trailing">
      {#if node.id === 'workspace:working_copy' && workingCopyChangeCount > 0}
        <span
          class="change-badge"
          data-testid="working-copy-badge"
          title={`Working Copy 未提交变更 ${workingCopyChangeCount} 项`}
        >
          {workingCopyChangeCount}
        </span>
      {/if}

      {#if node.kind === 'branch' && node.isHead}
        <span
          class="head-pill"
          data-testid="branch-head-indicator"
          title="当前检出分支 (HEAD)"
        >
          HEAD
        </span>
      {/if}

      {#if node.kind === 'branch' && ((node.ahead ?? 0) > 0 || (node.behind ?? 0) > 0)}
        <span class="sync-badge" data-testid="branch-sync-badge">
          {#if (node.ahead ?? 0) > 0}
            <span class="sync-ahead">↑{node.ahead}</span>
          {/if}
          {#if (node.behind ?? 0) > 0}
            <span class="sync-behind">↓{node.behind}</span>
          {/if}
        </span>
      {/if}

      {#if node.kind === 'branch_folder' && (node.badgeCount ?? 0) > 0}
        <span class="folder-count">{node.badgeCount}</span>
      {/if}
    </span>
  </button>

<style>
  .sidebar-row {
    display: flex;
    align-items: center;
    gap: var(--space-1);
    width: 100%;
    padding-block: var(--space-1);
    padding-inline-start: calc(var(--space-1) + var(--tree-depth, 0) * var(--space-3));
    padding-inline-end: var(--space-2);
    border: none;
    border-radius: var(--radius-sm);
    background: transparent;
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-sm);
    text-align: left;
    cursor: pointer;
  }

  .sidebar-row:hover {
    background: var(--bg-surface-hover);
  }

  .sidebar-row:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .sidebar-row-selected {
    background: var(--bg-selected);
    font-weight: 500;
  }

  .sidebar-row-selected:hover {
    background: var(--bg-selected);
  }

  .sidebar-row-folder {
    color: var(--text-secondary);
  }

  .sidebar-row-head .row-label {
    font-weight: 600;
  }

  .sidebar-row-disabled,
  .sidebar-row:disabled {
    opacity: 0.45;
    color: var(--text-muted);
    cursor: not-allowed;
  }

  .sidebar-row-disabled:hover,
  .sidebar-row:disabled:hover {
    background: transparent;
  }

  .row-prefix {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1);
    flex-shrink: 0;
    color: var(--text-muted);
  }

  .sidebar-row-selected .row-prefix {
    color: var(--accent-primary);
  }

  .chevron-icon {
    flex-shrink: 0;
    transition: transform 120ms ease;
  }

  .chevron-icon-expanded {
    transform: rotate(90deg);
  }

  .chevron-spacer {
    display: inline-block;
    width: var(--space-3);
    flex-shrink: 0;
  }

  .node-icon {
    flex-shrink: 0;
  }

  .row-label {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .row-trailing {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1);
    flex-shrink: 0;
  }

  .change-badge {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    padding: 0 var(--space-2);
    border-radius: var(--radius-pill);
    background: var(--accent-primary);
    color: var(--accent-contrast);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    font-weight: 600;
  }

  .head-pill {
    padding: 0 var(--space-1);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    color: var(--accent-primary);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    font-weight: 600;
  }

  .sync-badge {
    display: inline-flex;
    align-items: center;
    gap: var(--space-half);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    color: var(--text-secondary);
  }

  .sync-ahead,
  .sync-behind {
    white-space: nowrap;
  }

  .folder-count {
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    color: var(--text-muted);
  }
</style>
