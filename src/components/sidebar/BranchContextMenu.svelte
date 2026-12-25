<script lang="ts">
  // 分支右键上下文菜单浮层：保留原菜单 DOM、禁用原因与键盘事件接线，scoped 样式随视图迁移
  import type {
    BranchContextMenuItem,
    BranchContextMenuState,
  } from './branches-types';
  import type { RefTreeMode } from './ref-tree-types';
  import { resolveContextMenuAriaLabel } from './branches-model';

  let {
    contextMenu,
    mode,
    items,
    positionStyle,
    onAction,
    onKeyDown,
    onMenuElementChange,
  }: {
    contextMenu: BranchContextMenuState;
    mode: RefTreeMode;
    items: readonly BranchContextMenuItem[];
    positionStyle: string | undefined;
    onAction: (item: BranchContextMenuItem) => void;
    onKeyDown: (event: KeyboardEvent) => void;
    onMenuElementChange: (element: HTMLDivElement | null) => void;
  } = $props();
</script>

<div
  {@attach (node) => { onMenuElementChange(node); return () => { onMenuElementChange(null); }; }}
  class={[
    'branch-context-menu',
    positionStyle !== undefined && 'branch-context-menu-floating',
  ]}
  style={positionStyle}
  role="menu"
  tabindex={-1}
  data-testid="branch-context-menu"
  data-branch-context-menu="true"
  data-menu-mode={mode}
  data-target-ref={contextMenu.entry.fullName}
  data-target-short-name={contextMenu.entry.shortName}
  data-target-is-head={contextMenu.entry.isHead ? 'true' : 'false'}
  aria-label={resolveContextMenuAriaLabel(contextMenu.entry)}
  onkeydown={onKeyDown}
>
  <div
    class="branch-context-menu-header"
    data-testid="branch-context-menu-header"
  >
    <span
      class="branch-context-menu-target"
      title={contextMenu.entry.shortName}
    >
      {contextMenu.entry.shortName}
    </span>
    {#if contextMenu.entry.isHead}
      <span class="branch-context-head-tag">HEAD</span>
    {/if}
  </div>

  <div class="branch-context-menu-items">
    {#each items as item (item.id)}
      {#if item.id === 'merge_into_current'}
        <div class="branch-context-separator" role="separator"></div>
      {/if}
      <button
        type="button"
        role="menuitem"
        class={[
          'branch-context-item',
          item.destructive && 'branch-context-item-destructive',
          item.disabled && 'branch-context-item-disabled',
        ]}
        disabled={item.disabled}
        aria-disabled={item.disabled ? 'true' : undefined}
        data-testid={`branch-context-action-${item.id}`}
        data-action={item.id}
        title={item.disabled && item.disabledReason ? item.disabledReason : item.label}
        onclick={() => onAction(item)}
        onkeydown={onKeyDown}
      >
        <span class="branch-context-item-label">{item.label}</span>
        {#if item.disabled && item.disabledReason}
          <span
            class="branch-context-reason"
            data-testid={`branch-context-reason-${item.id}`}
          >
            {item.disabledReason}
          </span>
        {/if}
      </button>
    {/each}
  </div>
</div>

<style>
  .branch-context-menu {
    position: absolute;
    top: var(--space-3);
    inset-inline-end: var(--space-1);
    z-index: 40;
    min-width: var(--sidebar-min-width);
    max-width: calc(var(--sidebar-width) + var(--space-3));
    padding: var(--space-1);
    border: var(--space-hairline) solid var(--border-strong);
    border-radius: var(--radius-md);
    background: var(--bg-panel);
    color: var(--text-primary);
    box-shadow: 0 var(--space-1) var(--space-3) rgba(0, 0, 0, 0.18);
    outline: none;
  }

  .branch-context-menu-floating {
    position: fixed;
    inset-inline-end: auto;
  }

  .branch-context-menu-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-1);
    padding: var(--space-half) var(--space-2) var(--space-1);
    margin-bottom: var(--space-half);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
    min-width: 0;
  }

  .branch-context-menu-target {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    font-weight: 600;
    color: var(--text-secondary);
  }

  .branch-context-head-tag {
    flex-shrink: 0;
    padding: 0 var(--space-1);
    border-radius: var(--radius-sm);
    background: var(--bg-selected);
    color: var(--accent-primary);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    font-weight: 600;
  }

  .branch-context-menu-items {
    display: flex;
    flex-direction: column;
    gap: var(--space-hairline);
  }

  .branch-context-separator {
    height: var(--space-hairline);
    margin: var(--space-half) var(--space-1);
    background: var(--border-subtle);
  }

  .branch-context-item {
    display: flex;
    flex-direction: column;
    align-items: flex-start;
    gap: var(--space-hairline);
    width: 100%;
    padding: var(--space-1) var(--space-2);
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

  .branch-context-item:hover:not(:disabled) {
    background: var(--bg-surface-hover);
  }

  .branch-context-item:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .branch-context-item-destructive:not(:disabled) {
    color: var(--status-error-text);
  }

  .branch-context-item-destructive:hover:not(:disabled) {
    background: var(--status-error-bg);
  }

  .branch-context-item-disabled,
  .branch-context-item:disabled {
    opacity: 0.55;
    color: var(--text-muted);
    cursor: not-allowed;
  }

  .branch-context-item-label {
    white-space: nowrap;
  }

  .branch-context-reason {
    font-size: var(--font-size-xs);
    color: var(--text-muted);
    line-height: var(--line-height-base);
    white-space: normal;
  }
</style>
