<script lang="ts">
  // 引用树单行节点：清晰区分正在浏览（Selected）、当前检出（HEAD）、本地/远端/标签角色、紧贴分支名的上下游差值与折叠含 HEAD 提示
  import {
    formatRefAheadBehind,
    formatRefRowAriaLabel,
    getRefTreeNodeTestId,
  } from './ref-tree-format';
  import type { RefTreeVisibleNode } from './ref-tree-types';

  let {
    node,
    activeSelectedId,
    effectiveFocusedId,
    testIdPrefix,
    effectiveDirty,
    onActivate,
    onDoubleActivate,
    onContextMenu,
    onKeyDown,
    onFocus,
  }: {
    node: RefTreeVisibleNode;
    activeSelectedId: string | null;
    effectiveFocusedId: string | null;
    testIdPrefix: string;
    effectiveDirty: boolean;
    onActivate: (node: RefTreeVisibleNode) => void;
    onDoubleActivate: (node: RefTreeVisibleNode) => void;
    onContextMenu: (node: RefTreeVisibleNode, event: MouseEvent) => void;
    onKeyDown: (node: RefTreeVisibleNode, event: KeyboardEvent) => void;
    onFocus: (node: RefTreeVisibleNode) => void;
  } = $props();

  const isLocalHead = $derived<boolean>(
    node.kind === 'ref' && node.group === 'local' && node.entry?.isHead === true,
  );
  const delta = $derived(
    node.kind === 'ref' && node.group === 'local' && node.entry
      ? formatRefAheadBehind(node.entry.aheadBehind)
      : null,
  );
  const isSelected = $derived(node.selectable && activeSelectedId === node.id);
  const showDivergedMark = $derived<boolean>(
    delta !== null &&
      delta.diverged &&
      !(delta.ahead > 0 && delta.behind > 0),
  );
  const hasTrailing = $derived<boolean>(
    isLocalHead ||
      (delta !== null && delta.hasDelta) ||
      ((node.kind === 'folder' ||
        node.kind === 'remote_group' ||
        node.kind === 'section') &&
        (node.refCount ?? 0) > 0),
  );
  const rowAriaLabel = $derived<string>(
    formatRefRowAriaLabel(node, {
      isSelected,
      effectiveDirty,
      delta,
    }),
  );

  function handleNodeClick(target: RefTreeVisibleNode): void {
    onActivate(target);
  }

  function handleNodeDoubleClick(target: RefTreeVisibleNode): void {
    onDoubleActivate(target);
  }

  function handleNodeContextMenu(
    target: RefTreeVisibleNode,
    event: MouseEvent,
  ): void {
    onContextMenu(target, event);
  }

  function handleNodeKeyDown(
    target: RefTreeVisibleNode,
    event: KeyboardEvent,
  ): void {
    onKeyDown(target, event);
  }
</script>

<button
  type="button"
  class={[
    'ref-row',
    isSelected && 'ref-row-selected',
    node.kind === 'section' && 'ref-row-section',
    node.kind === 'remote_group' && 'ref-row-remote-group',
    node.kind === 'folder' && 'ref-row-folder',
    node.kind === 'ref' && node.group === 'local' && 'ref-row-local',
    node.kind === 'ref' && node.group === 'remote' && 'ref-row-remote',
    node.kind === 'ref' && node.group === 'tag' && 'ref-row-tag',
    isLocalHead && 'ref-row-head',
  ]}
  style={`--tree-depth: ${node.depth}`}
  role="treeitem"
  aria-level={node.depth + 1}
  aria-selected={isSelected}
  aria-expanded={node.expandable ? node.expanded : undefined}
  aria-label={rowAriaLabel}
  data-node-id={node.id}
  data-node-kind={node.kind}
  data-ref-group={node.group}
  data-ref-kind={node.entry?.kind}
  data-full-name={node.fullName}
  data-short-name={node.entry?.shortName}
  data-depth={node.depth}
  data-head={isLocalHead ? 'true' : undefined}
  data-browsing={isSelected ? 'true' : undefined}
  data-dirty={isLocalHead && effectiveDirty ? 'true' : undefined}
  data-contains-head={node.kind !== 'ref' && node.hasHead ? 'true' : undefined}
  data-testid={getRefTreeNodeTestId(node, testIdPrefix)}
  title={node.title}
  tabindex={effectiveFocusedId === node.id ? 0 : -1}
  onclick={() => handleNodeClick(node)}
  ondblclick={() => handleNodeDoubleClick(node)}
  oncontextmenu={(event) => handleNodeContextMenu(node, event)}
  onkeydown={(event) => handleNodeKeyDown(node, event)}
  onfocus={() => onFocus(node)}
>
  <span class="ref-main">
    <span class="ref-prefix">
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

      {#if node.kind === 'folder'}
        <svg
          class="ref-icon"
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
      {:else if node.kind === 'remote_group'}
        <svg
          class="ref-icon ref-icon-remote"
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
      {:else if node.kind === 'ref' && node.group === 'tag'}
        <svg
          class="ref-icon ref-icon-tag"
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
      {:else if node.kind === 'ref' && node.group === 'remote'}
        <svg
          class="ref-icon ref-icon-remote"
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
      {:else if node.kind === 'ref'}
        <svg
          class={['ref-icon ref-icon-local', isLocalHead && 'ref-icon-head']}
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
      {/if}
    </span>

    <span class="ref-label" title={node.title}>{node.label}</span>
  </span>

  {#if hasTrailing}
    <span
      class={[
        'ref-trailing',
        (node.kind === 'folder' ||
          node.kind === 'remote_group' ||
          node.kind === 'section') &&
          'ref-trailing-end',
      ]}
    >
      {#if isLocalHead}
        <span
          class="head-pill"
          data-testid={`${testIdPrefix}-head-indicator`}
          title="当前检出分支 (HEAD)"
        >
          HEAD
        </span>
        {#if effectiveDirty}
          <span
            class="dirty-dot"
            data-testid={`${testIdPrefix}-dirty-indicator`}
            title="当前工作区存在未提交改动"
            aria-label="当前工作区存在未提交改动"
          >
            *
          </span>
        {/if}
      {/if}

      {#if delta && delta.hasDelta}
        <span
          class={['ref-sync-badge', delta.diverged && 'ref-sync-badge-diverged']}
          data-testid={`${testIdPrefix}-sync-badge`}
          data-ahead={delta.ahead}
          data-behind={delta.behind}
          data-diverged={delta.diverged ? 'true' : 'false'}
          title={delta.ariaLabel}
          aria-label={delta.ariaLabel}
        >
          {#if showDivergedMark}
            <span
              class="sync-diverged-mark"
              data-testid={`${testIdPrefix}-diverged-badge`}
            >
              ⇅
            </span>
          {/if}
          {#if delta.ahead > 0}
            <span
              class="sync-ahead"
              data-testid={`${testIdPrefix}-ahead-badge`}
            >
              ↑{delta.ahead}
            </span>
          {/if}
          {#if delta.behind > 0}
            <span
              class="sync-behind"
              data-testid={`${testIdPrefix}-behind-badge`}
            >
              ↓{delta.behind}
            </span>
          {/if}
        </span>
      {/if}

      {#if (node.kind === 'folder' || node.kind === 'remote_group' || node.kind === 'section') && (node.refCount ?? 0) > 0}
        {#if node.kind !== 'section' && node.hasHead && !node.expanded}
          <span
            class="folder-head-badge"
            data-testid={`${testIdPrefix}-folder-head-indicator`}
            title="此折叠目录包含当前 HEAD 分支"
            aria-label="包含当前 HEAD 分支"
          >
            <span class="folder-head-dot" aria-hidden="true"></span>
            <span>HEAD</span>
          </span>
        {/if}
        <span
          class="folder-count"
          data-testid={`${testIdPrefix}-folder-count`}
        >
          {node.refCount}
        </span>
      {/if}
    </span>
  {/if}
</button>

<style>
  .ref-row {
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

  .ref-row:hover {
    background: var(--bg-surface-hover);
  }

  .ref-row:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .ref-row-selected {
    background: var(--bg-selected);
    box-shadow:
      inset var(--sidebar-indicator-width) 0 0 var(--accent-primary),
      inset 0 0 0 var(--space-hairline) var(--sidebar-selected-border);
    font-weight: 500;
  }

  .ref-row-selected:hover {
    background: var(--bg-selected);
  }

  .ref-row-selected:focus-visible {
    box-shadow:
      inset var(--sidebar-indicator-width) 0 0 var(--accent-primary),
      inset 0 0 0 var(--space-hairline) var(--sidebar-selected-border),
      var(--focus-ring);
  }

  .ref-row-section {
    color: var(--text-muted);
    font-size: var(--font-size-xs);
    font-weight: 600;
    letter-spacing: var(--letter-spacing-heading);
  }

  .ref-row-remote-group,
  .ref-row-folder {
    color: var(--text-secondary);
  }

  .ref-row-head .ref-label {
    font-weight: 600;
  }

  .ref-main {
    display: inline-flex;
    align-items: center;
    gap: var(--sidebar-row-inner-gap);
    flex: 1 1 var(--sidebar-main-min-width);
    min-width: min(100%, var(--sidebar-main-min-width));
    max-width: 100%;
  }

  .ref-prefix {
    display: inline-flex;
    align-items: center;
    gap: var(--sidebar-row-inner-gap);
    flex-shrink: 0;
    color: var(--text-muted);
  }

  .ref-row-selected .ref-prefix {
    color: var(--accent-primary);
  }

  .ref-row-head .ref-prefix {
    color: var(--sidebar-head-accent);
  }

  .ref-icon-remote {
    color: var(--sidebar-remote-accent);
  }

  .ref-row-selected .ref-icon-remote {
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

  .ref-icon {
    flex-shrink: 0;
  }

  .ref-label {
    flex: 0 1 auto;
    min-width: min(var(--sidebar-label-min-width), calc(100% - var(--space-4) - var(--space-4)));
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .ref-trailing {
    display: inline-flex;
    align-items: center;
    justify-content: flex-end;
    flex-wrap: wrap;
    gap: var(--sidebar-badge-gap);
    flex-shrink: 0;
    max-width: 100%;
    margin-inline-start: auto;
  }

  .ref-trailing-end {
    margin-inline-start: auto;
  }

  .head-pill {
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

  .dirty-dot {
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

  .ref-sync-badge {
    display: inline-flex;
    align-items: center;
    gap: var(--space-half);
    flex-shrink: 0;
    padding: 0 var(--sidebar-badge-pad-x);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    color: var(--text-secondary);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    white-space: nowrap;
  }

  .ref-sync-badge-diverged {
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
    font-weight: 600;
  }

  .sync-diverged-mark,
  .sync-ahead,
  .sync-behind {
    white-space: nowrap;
  }

  .folder-head-badge {
    display: inline-flex;
    align-items: center;
    gap: var(--space-half);
    flex-shrink: 0;
    padding: 0 var(--sidebar-badge-pad-x);
    border: var(--space-hairline) solid var(--sidebar-head-border);
    border-radius: var(--radius-sm);
    background: var(--sidebar-head-bg);
    color: var(--sidebar-head-text);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    font-weight: 600;
    white-space: nowrap;
  }

  .folder-head-dot {
    display: inline-block;
    width: var(--space-1);
    height: var(--space-1);
    border-radius: var(--radius-pill);
    background: var(--sidebar-head-accent);
    flex-shrink: 0;
  }

  .folder-count {
    flex-shrink: 0;
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    color: var(--text-muted);
    white-space: nowrap;
  }
</style>
