<script lang="ts">
  // 侧边栏远端右键上下文菜单（12D.3）
  import type { RemoteEntry } from '$lib/ipc';
  import type {
    RemoteContextActionId,
    RemoteContextMenuItem,
  } from './remotes-model';

  interface RemoteContextMenuProps {
    remote: RemoteEntry;
    items: readonly RemoteContextMenuItem[];
    menuStyle?: string;
    onMenuElementMount?: (el: HTMLDivElement | null) => void;
    onSelectAction: (actionId: RemoteContextActionId, remote: RemoteEntry) => void;
  }

  let {
    remote,
    items,
    menuStyle = undefined,
    onMenuElementMount = undefined,
    onSelectAction,
  }: RemoteContextMenuProps = $props();
</script>

<div
  {@attach (node) => {
    onMenuElementMount?.(node);
    return () => {
      onMenuElementMount?.(null);
    };
  }}
  class={[
    'remote-context-menu',
    menuStyle !== undefined && 'remote-context-menu-floating',
  ]}
  style={menuStyle}
  role="menu"
  tabindex={-1}
  data-testid="remote-context-menu"
  data-target-remote={remote.name}
  aria-label={`远端操作菜单：${remote.name}`}
>
  <div class="remote-context-menu-header">
    <span class="remote-context-role">远端</span>
    <span class="remote-context-target" title={remote.name}>
      {remote.name}
    </span>
  </div>
  <div class="remote-context-menu-items">
    {#each items as item (item.id)}
      {#if item.id === 'delete'}
        <div class="remote-context-separator" role="separator"></div>
      {/if}
      <button
        type="button"
        role="menuitem"
        class={[
          'remote-context-item',
          item.destructive && 'remote-context-item-destructive',
          item.disabled && 'remote-context-item-disabled',
        ]}
        disabled={item.disabled}
        aria-disabled={item.disabled ? 'true' : undefined}
        data-testid={`remote-context-action-${item.id}`}
        data-action={item.id}
        title={item.disabled && item.disabledReason
          ? item.disabledReason
          : (item.description ?? item.label)}
        onclick={() => {
          if (!item.disabled) {
            onSelectAction(item.id, remote);
          }
        }}
      >
        <span class="remote-context-item-label">{item.label}</span>
        {#if !item.disabled && item.description}
          <span class="remote-context-hint">{item.description}</span>
        {/if}
        {#if item.disabled && item.disabledReason}
          <span class="remote-context-reason">{item.disabledReason}</span>
        {/if}
      </button>
    {/each}
  </div>
</div>

<style>
  .remote-context-menu {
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

  .remote-context-menu-floating {
    position: fixed;
    inset-inline-end: auto;
  }

  .remote-context-menu-header {
    display: flex;
    align-items: center;
    gap: var(--space-1);
    padding: var(--space-half) var(--space-2) var(--space-1);
    margin-bottom: var(--space-half);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
  }

  .remote-context-role {
    padding: 0 var(--space-1);
    border-radius: var(--radius-sm);
    background: var(--bg-segment);
    color: var(--sidebar-remote-accent);
    font-size: var(--font-size-xs);
    font-weight: 600;
  }

  .remote-context-target {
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

  .remote-context-menu-items {
    display: flex;
    flex-direction: column;
    gap: var(--space-hairline);
  }

  .remote-context-separator {
    height: var(--space-hairline);
    margin: var(--space-half) var(--space-1);
    background: var(--border-subtle);
  }

  .remote-context-item {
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

  .remote-context-item:hover:not(:disabled) {
    background: var(--bg-surface-hover);
  }

  .remote-context-item:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .remote-context-item-destructive:not(:disabled) {
    color: var(--status-error-text);
  }

  .remote-context-item-destructive:hover:not(:disabled) {
    background: var(--status-error-bg);
  }

  .remote-context-item-disabled,
  .remote-context-item:disabled {
    opacity: 0.55;
    color: var(--text-muted);
    cursor: not-allowed;
  }

  .remote-context-item-label {
    white-space: nowrap;
  }

  .remote-context-hint,
  .remote-context-reason {
    font-size: var(--font-size-xs);
    color: var(--text-muted);
    line-height: var(--line-height-base);
    white-space: normal;
  }
</style>
