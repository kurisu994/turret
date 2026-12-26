<script lang="ts">
  // 侧边栏普通树节点行：工作区脏标记、本地/远端图标区分、折叠含 HEAD 指示与紧贴分支名的差值展示
  import type { SidebarVisibleNode } from '$stores/focus.svelte';
  import {
    formatWorkingCopyBadgeCount,
    getSidebarDisabledTitle,
    getSidebarNodeTestId,
  } from './sidebar-model';

  let {
    node,
    activeSelectedId,
    effectiveFocusedId,
    workingCopyChangeCount,
    workingCopyDirty = undefined,
    onActivate,
    onFocus,
  }: {
    node: SidebarVisibleNode;
    activeSelectedId: string | null;
    effectiveFocusedId: string | null;
    workingCopyChangeCount: number;
    workingCopyDirty?: boolean;
    onActivate: (node: SidebarVisibleNode) => void;
    onFocus: (node: SidebarVisibleNode) => void;
  } = $props();

  const isSelected = $derived<boolean>(
    !node.disabled && activeSelectedId === node.id,
  );
  const isWorkingCopyNode = $derived<boolean>(
    node.id === 'workspace:working_copy',
  );
  const isWorkingCopyDirty = $derived<boolean>(
    isWorkingCopyNode &&
      (workingCopyDirty === true || workingCopyChangeCount > 0),
  );
  const workingCopyBadgeText = $derived<string>(
    formatWorkingCopyBadgeCount(workingCopyChangeCount),
  );
  const isBranchRow = $derived<boolean>(
    node.kind === 'branch' || node.kind === 'remote_branch',
  );
  const hasTrailing = $derived<boolean>(
    isWorkingCopyDirty ||
      (isWorkingCopyNode && workingCopyChangeCount > 0) ||
      (node.kind === 'branch' &&
        (node.isHead === true ||
          (node.ahead ?? 0) > 0 ||
          (node.behind ?? 0) > 0)) ||
      (node.kind === 'branch_folder' &&
        ((node.hasHead === true && !node.expanded) ||
          (node.badgeCount ?? 0) > 0)),
  );

  const rowTitle = $derived.by<string | undefined>(() => {
    const disabledTitle = getSidebarDisabledTitle(node);
    if (disabledTitle !== undefined) {
      return disabledTitle;
    }
    if (isWorkingCopyNode) {
      return workingCopyChangeCount > 0
        ? `Working Copy · ${workingCopyChangeCount} 项未提交改动`
        : isWorkingCopyDirty
          ? 'Working Copy · 工作区存在未提交改动'
          : 'Working Copy · 工作区干净';
    }
    if (node.kind === 'branch_folder' && !node.expanded && node.hasHead) {
      return `${node.fullName} · 包含当前 HEAD 分支`;
    }
    if (node.kind === 'remote_branch') {
      return `远端分支 · ${node.fullName}`;
    }
    if (node.kind === 'branch' && node.isHead) {
      return `${node.fullName} · 当前 HEAD`;
    }
    return node.fullName;
  });

  function handleItemClick(target: SidebarVisibleNode): void {
    onActivate(target);
  }
</script>

  <button
    type="button"
    class={[
      'sidebar-row',
      isSelected && 'sidebar-row-selected',
      node.kind === 'workspace' && 'sidebar-row-workspace',
      node.kind === 'branch_folder' && 'sidebar-row-folder',
      node.kind === 'remote_branch' && 'sidebar-row-remote',
      node.isHead && 'sidebar-row-head',
      node.disabled && 'sidebar-row-disabled',
    ]}
    style={`--tree-depth: ${node.depth}`}
    role="treeitem"
    disabled={node.disabled}
    aria-disabled={node.disabled ? 'true' : undefined}
    aria-level={node.depth + 2}
    aria-selected={isSelected}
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
    data-browsing={isSelected ? 'true' : undefined}
    data-dirty={isWorkingCopyDirty ? 'true' : undefined}
    data-contains-head={node.kind === 'branch_folder' && node.hasHead ? 'true' : undefined}
    data-change-count={isWorkingCopyNode
      ? workingCopyChangeCount
      : undefined}
    data-testid={getSidebarNodeTestId(node)}
    title={rowTitle}
    tabindex={!node.disabled && effectiveFocusedId === node.id ? 0 : -1}
    onclick={() => handleItemClick(node)}
    onfocus={() => onFocus(node)}
  >
    <span class="row-main">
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
        {:else if node.kind !== 'workspace'}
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
        {:else if node.kind === 'remote_branch'}
          <svg
            class="node-icon node-icon-remote"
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
            <path d="M4.5 11.5h7a2.5 2.5 0 0 0 .3-4.98A3.75 3.75 0 0 0 4.6 5.6a2.5 2.5 0 0 0-.1 5.9Z" />
          </svg>
        {:else if node.kind === 'branch'}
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

      <span class="row-label" title={rowTitle ?? node.fullName}>{node.label}</span>
    </span>

    {#if hasTrailing}
      <span class={['row-trailing', !isBranchRow && 'row-trailing-end']}>
        {#if isWorkingCopyDirty}
          <span
            class="working-copy-dirty-dot"
            data-testid="working-copy-dirty-indicator"
            title="工作区存在未提交改动"
            aria-label="工作区存在未提交改动"
          >
            *
          </span>
        {/if}

        {#if isWorkingCopyNode && workingCopyChangeCount > 0}
          <span
            class="change-badge"
            data-testid="working-copy-badge"
            data-change-count={workingCopyChangeCount}
            title={`Working Copy 未提交变更 ${workingCopyChangeCount} 项`}
            aria-label={`Working Copy 未提交变更 ${workingCopyChangeCount} 项`}
          >
            {workingCopyBadgeText}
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

        {#if node.kind === 'branch_folder' && node.hasHead && !node.expanded}
          <span
            class="folder-head-badge"
            data-testid="sidebar-folder-head-indicator"
            title="此折叠目录包含当前 HEAD 分支"
            aria-label="包含当前 HEAD 分支"
          >
            HEAD
          </span>
        {/if}

        {#if node.kind === 'branch_folder' && (node.badgeCount ?? 0) > 0}
          <span class="folder-count">{node.badgeCount}</span>
        {/if}
      </span>
    {/if}
  </button>

<style>
  .sidebar-row {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    column-gap: var(--sidebar-row-inner-gap);
    row-gap: var(--space-half);
    width: 100%;
    max-width: 100%;
    min-width: 0;
    min-height: var(--sidebar-row-min-height);
    padding-block: var(--space-1);
    padding-inline-start: calc(var(--space-1) + min(var(--tree-depth, 0), 5) * var(--sidebar-indent-step));
    padding-inline-end: var(--sidebar-row-pad-end);
    border: none;
    border-radius: var(--radius-sm);
    background: transparent;
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-sm);
    text-align: left;
    cursor: pointer;
    box-sizing: border-box;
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
    box-shadow:
      inset var(--sidebar-indicator-width) 0 0 var(--accent-primary),
      inset 0 0 0 var(--space-hairline) var(--sidebar-selected-border);
    font-weight: 500;
  }

  .sidebar-row-selected:hover {
    background: var(--bg-selected);
  }

  .sidebar-row-selected:focus-visible {
    box-shadow:
      inset var(--sidebar-indicator-width) 0 0 var(--accent-primary),
      inset 0 0 0 var(--space-hairline) var(--sidebar-selected-border),
      var(--focus-ring);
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

  .row-main {
    display: inline-flex;
    align-items: center;
    gap: var(--sidebar-row-inner-gap);
    flex: 1 1 var(--sidebar-main-min-width);
    min-width: min(100%, var(--sidebar-main-min-width));
    max-width: 100%;
  }

  .sidebar-row-workspace .row-main {
    flex: 1 1 var(--sidebar-workspace-main-min-width);
    min-width: min(100%, var(--sidebar-workspace-main-min-width));
  }

  .row-prefix {
    display: inline-flex;
    align-items: center;
    gap: var(--sidebar-row-inner-gap);
    flex-shrink: 0;
    color: var(--text-muted);
  }

  .sidebar-row-selected .row-prefix {
    color: var(--accent-primary);
  }

  .sidebar-row-head .row-prefix {
    color: var(--sidebar-head-accent);
  }

  .node-icon-remote {
    color: var(--sidebar-remote-accent);
  }

  .sidebar-row-selected .node-icon-remote {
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
    flex: 0 1 auto;
    min-width: min(var(--sidebar-label-min-width), calc(100% - var(--space-4) - var(--space-4)));
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .row-trailing {
    display: inline-flex;
    align-items: center;
    justify-content: flex-end;
    flex-wrap: wrap;
    gap: var(--sidebar-badge-gap);
    flex-shrink: 0;
    max-width: 100%;
    margin-inline-start: auto;
  }

  .row-trailing-end {
    margin-inline-start: auto;
  }

  .working-copy-dirty-dot {
    flex-shrink: 0;
    padding: 0 var(--sidebar-badge-pad-x);
    border-radius: var(--radius-pill);
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    font-weight: 700;
    white-space: nowrap;
  }

  .change-badge {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    padding: 0 var(--sidebar-badge-pad-x);
    border-radius: var(--radius-pill);
    background: var(--accent-primary);
    color: var(--accent-contrast);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    font-weight: 600;
    white-space: nowrap;
  }

  .head-pill,
  .folder-head-badge {
    flex-shrink: 0;
    padding: 0 var(--sidebar-badge-pad-x);
    border: var(--space-hairline) solid var(--sidebar-head-border);
    border-radius: var(--radius-sm);
    background: var(--sidebar-head-bg);
    color: var(--sidebar-head-text);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    font-weight: 700;
    white-space: nowrap;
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
