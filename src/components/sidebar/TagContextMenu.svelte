<script lang="ts">
  // 侧边栏标签右键上下文菜单（12E.2）
  import type { TagEntry } from '$lib/ipc';
  import {
    formatTagKindLabel,
    type TagContextActionId,
    type TagContextMenuItem,
  } from './tags-model';

  interface TagContextMenuProps {
    tag: TagEntry;
    items: readonly TagContextMenuItem[];
    menuStyle?: string;
    onMenuElementMount?: (el: HTMLDivElement | null) => void;
    onSelectAction: (actionId: TagContextActionId, tag: TagEntry) => void;
  }

  let {
    tag,
    items,
    menuStyle = undefined,
    onMenuElementMount = undefined,
    onSelectAction,
  }: TagContextMenuProps = $props();
</script>

<div
  {@attach (node) => {
    onMenuElementMount?.(node);
    return () => {
      onMenuElementMount?.(null);
    };
  }}
  class={[
    'tag-context-menu',
    menuStyle !== undefined && 'tag-context-menu-floating',
  ]}
  style={menuStyle}
  role="menu"
  tabindex={-1}
  data-testid="tag-context-menu"
  data-target-tag={tag.name}
  aria-label={`标签操作菜单：${tag.name}`}
>
  <div class="tag-context-menu-header">
    <span class="tag-context-role">
      {formatTagKindLabel(tag.kind)}标签
    </span>
    <span class="tag-context-target" title={tag.name}>
      {tag.name}
    </span>
  </div>
  <div class="tag-context-menu-items">
    {#each items as item (item.id)}
      {#if item.id === 'delete_local'}
        <div class="tag-context-separator" role="separator"></div>
      {/if}
      <button
        type="button"
        role="menuitem"
        class={[
          'tag-context-item',
          item.destructive && 'tag-context-item-destructive',
          item.disabled && 'tag-context-item-disabled',
        ]}
        disabled={item.disabled}
        aria-disabled={item.disabled ? 'true' : undefined}
        data-testid={`tag-context-action-${item.id}`}
        data-action={item.id}
        title={item.disabled && item.disabledReason
          ? item.disabledReason
          : (item.description ?? item.label)}
        onclick={() => {
          if (!item.disabled) {
            onSelectAction(item.id, tag);
          }
        }}
      >
        <span class="tag-context-item-label">{item.label}</span>
        {#if !item.disabled && item.description}
          <span class="tag-context-hint">{item.description}</span>
        {/if}
        {#if item.disabled && item.disabledReason}
          <span class="tag-context-reason">{item.disabledReason}</span>
        {/if}
      </button>
    {/each}
  </div>
</div>

<style>
  .tag-context-menu {
    position: absolute;
    top: var(--space-3);
    inset-inline-end: var(--space-1);
    z-index: 44;
    min-width: var(--sidebar-menu-min-width);
    max-width: var(--sidebar-menu-max-width);
    max-height: var(--sidebar-menu-max-height);
    overflow-y: auto;
    box-sizing: border-box;
    padding: var(--space-1);
    border: var(--space-hairline) solid var(--border-strong);
    border-radius: var(--radius-md);
    background: var(--bg-panel);
    color: var(--text-primary);
    box-shadow: var(--shadow-popover);
    outline: none;
  }

  .tag-context-menu-floating {
    position: fixed;
    inset-inline-end: auto;
  }

  .tag-context-menu-header {
    display: flex;
    align-items: center;
    gap: var(--space-1);
    padding: var(--space-half) var(--space-2) var(--space-1);
    margin-bottom: var(--space-half);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
  }

  .tag-context-role {
    flex-shrink: 0;
    padding: 0 var(--space-1);
    border-radius: var(--radius-sm);
    background: var(--bg-segment);
    color: var(--accent-primary);
    font-size: var(--font-size-xs);
    font-weight: 600;
  }

  .tag-context-target {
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

  .tag-context-menu-items {
    display: flex;
    flex-direction: column;
    gap: var(--space-hairline);
  }

  .tag-context-separator {
    height: var(--space-hairline);
    margin: var(--space-half) var(--space-1);
    background: var(--border-subtle);
  }

  .tag-context-item {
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

  .tag-context-item:hover:not(:disabled) {
    background: var(--bg-surface-hover);
  }

  .tag-context-item:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .tag-context-item-destructive:not(:disabled) {
    color: var(--status-error-text);
  }

  .tag-context-item-destructive:hover:not(:disabled) {
    background: var(--status-error-bg);
  }

  .tag-context-item-disabled,
  .tag-context-item:disabled {
    opacity: 0.55;
    color: var(--text-muted);
    cursor: not-allowed;
  }

  .tag-context-item-label {
    white-space: nowrap;
  }

  .tag-context-hint,
  .tag-context-reason {
    font-size: var(--font-size-xs);
    color: var(--text-muted);
    line-height: var(--line-height-base);
    white-space: normal;
  }
</style>
