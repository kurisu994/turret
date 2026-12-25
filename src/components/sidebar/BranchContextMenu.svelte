<script lang="ts">
  // 分支右键上下文菜单浮层：保留原菜单 DOM、禁用原因与键盘事件接线，挂载后结合实测宽高动态重钳位并启用视口最大高度滚动兜底
  import { tick } from 'svelte';
  import type {
    BranchContextMenuItem,
    BranchContextMenuState,
  } from './branches-types';
  import type { RefTreeMode } from './ref-tree-types';
  import {
    resolveContextMenuAriaLabel,
    resolveContextMenuRoleBadge,
  } from './branches-model';
  import { computeBranchContextMenuPositionStyle } from './branches-menu';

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

  let localMenuElement = $state<HTMLDivElement | null>(null);
  let measuredSize = $state<{ width: number; height: number } | null>(null);
  let viewportTick = $state<number>(0);

  const isDetachedMenu = $derived<boolean>(contextMenu.isDetachedHead === true);
  const roleBadge = $derived(
    resolveContextMenuRoleBadge(contextMenu.entry, isDetachedMenu),
  );

  /** 读取当前菜单真实渲染宽高，用于在多行副说明换行后精确重钳位 */
  function readMeasuredMenuSize(
    element: HTMLDivElement | null,
  ): { width: number; height: number } | null {
    if (
      element === null ||
      typeof element.getBoundingClientRect !== 'function'
    ) {
      return null;
    }
    try {
      const rect = element.getBoundingClientRect();
      const width = Number.isFinite(rect.width) ? Math.ceil(rect.width) : 0;
      const height = Number.isFinite(rect.height) ? Math.ceil(rect.height) : 0;
      if (width > 0 && height > 0) {
        return { width, height };
      }
    } catch {
      return null;
    }
    return null;
  }

  // 菜单挂载、坐标变化、菜单项变化或视口缩放后，通过 tick() 读取真实渲染宽高重新钳位
  $effect(() => {
    const el = localMenuElement;
    void contextMenu.clientX;
    void contextMenu.clientY;
    void contextMenu.entry.fullName;
    void items.length;
    void viewportTick;

    if (!el) {
      measuredSize = null;
      return;
    }

    const syncMeasured = (): void => {
      const next = readMeasuredMenuSize(el);
      if (next === null) {
        if (measuredSize !== null) {
          measuredSize = null;
        }
        return;
      }
      if (
        measuredSize === null ||
        measuredSize.width !== next.width ||
        measuredSize.height !== next.height
      ) {
        measuredSize = next;
      }
    };

    syncMeasured();
    let cancelled = false;
    void tick().then(() => {
      if (!cancelled && localMenuElement === el) {
        syncMeasured();
      }
    });
    return () => {
      cancelled = true;
    };
  });

  // 监听窗口尺寸变化以在缩放时重新钳位菜单，防止浮层掉出视口
  $effect(() => {
    if (
      typeof window === 'undefined' ||
      typeof window.addEventListener !== 'function'
    ) {
      return;
    }
    const handleResize = (): void => {
      viewportTick += 1;
    };
    window.addEventListener('resize', handleResize);
    return () => {
      window.removeEventListener('resize', handleResize);
    };
  });

  const effectivePositionStyle = $derived.by<string | undefined>(() => {
    void viewportTick;
    if (contextMenu.clientX <= 0 && contextMenu.clientY <= 0) {
      return positionStyle;
    }
    if (measuredSize !== null) {
      return computeBranchContextMenuPositionStyle(contextMenu, {
        items,
        measuredWidth: measuredSize.width,
        measuredHeight: measuredSize.height,
      });
    }
    return (
      computeBranchContextMenuPositionStyle(contextMenu, { items }) ??
      positionStyle
    );
  });
</script>

<div
  {@attach (node) => {
    localMenuElement = node;
    onMenuElementChange(node);
    return () => {
      localMenuElement = null;
      onMenuElementChange(null);
    };
  }}
  class={[
    'branch-context-menu',
    effectivePositionStyle !== undefined && 'branch-context-menu-floating',
  ]}
  style={effectivePositionStyle}
  role="menu"
  tabindex={-1}
  data-testid="branch-context-menu"
  data-branch-context-menu="true"
  data-menu-mode={isDetachedMenu ? 'detached' : mode}
  data-menu-role={roleBadge.role}
  data-target-ref={contextMenu.entry.fullName}
  data-target-short-name={contextMenu.entry.shortName}
  data-target-is-head={contextMenu.entry.isHead ? 'true' : 'false'}
  aria-label={resolveContextMenuAriaLabel(contextMenu.entry, isDetachedMenu)}
  onkeydown={onKeyDown}
>
  <div
    class="branch-context-menu-header"
    data-testid="branch-context-menu-header"
  >
    <span
      class={[
        'branch-context-role-tag',
        `branch-context-role-tag-${roleBadge.role}`,
      ]}
      data-testid="branch-context-role-badge"
    >
      {roleBadge.label}
    </span>
    <span
      class="branch-context-menu-target"
      title={contextMenu.entry.shortName}
    >
      {contextMenu.entry.shortName}
    </span>
    {#if contextMenu.entry.isHead && !isDetachedMenu}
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
        title={item.disabled && item.disabledReason
          ? item.disabledReason
          : (item.description ?? item.label)}
        onclick={() => onAction(item)}
        onkeydown={onKeyDown}
      >
        <span class="branch-context-item-label">{item.label}</span>
        {#if !item.disabled && item.description}
          <span
            class="branch-context-hint"
            data-testid={`branch-context-hint-${item.id}`}
          >
            {item.description}
          </span>
        {/if}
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
    min-width: var(--sidebar-menu-min-width);
    max-width: var(--sidebar-menu-max-width);
    max-height: var(--sidebar-menu-max-height);
    overflow-y: auto;
    overscroll-behavior: contain;
    box-sizing: border-box;
    padding: var(--space-1);
    border: var(--space-hairline) solid var(--border-strong);
    border-radius: var(--radius-md);
    background: var(--bg-panel);
    color: var(--text-primary);
    box-shadow: var(--shadow-popover);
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

  .branch-context-role-tag {
    flex-shrink: 0;
    padding: 0 var(--space-1);
    border-radius: var(--radius-sm);
    background: var(--bg-segment);
    color: var(--text-secondary);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    font-weight: 600;
    white-space: nowrap;
  }

  .branch-context-role-tag-remote {
    color: var(--sidebar-remote-accent);
  }

  .branch-context-role-tag-detached {
    background: var(--sidebar-detached-bg);
    color: var(--sidebar-detached-text);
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
    border: var(--space-hairline) solid var(--sidebar-head-border);
    border-radius: var(--radius-sm);
    background: var(--sidebar-head-bg);
    color: var(--sidebar-head-text);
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

  .branch-context-hint {
    font-size: var(--font-size-xs);
    color: var(--text-secondary);
    line-height: var(--line-height-base);
    white-space: normal;
  }

  .branch-context-reason {
    font-size: var(--font-size-xs);
    color: var(--text-muted);
    line-height: var(--line-height-base);
    white-space: normal;
  }
</style>
