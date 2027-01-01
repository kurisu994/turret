<script lang="ts">
  // 提交历史行右键上下文菜单（12C.2）：
  // - 严格仅暴露 Copy SHA / Checkout / New Branch / New Tag(disabled) / Revert / Reset，绝不包含任何 Cherry-pick 发起入口；
  // - 支持视口边界自动翻转与实测宽高重钳位、键盘上下/Home/End/Escape 导航及打开当次令牌守护。
  import { onDestroy, tick, untrack } from 'svelte';
  import {
    computeHistoryMenuPositionStyle,
    type HistoryContextMenuItem,
    type HistoryContextMenuState,
    type HistoryMenuInvocationContext,
  } from './history-menu-model';

  interface HistoryMenuProps {
    contextMenu: HistoryContextMenuState;
    items: readonly HistoryContextMenuItem[];
    positionStyle?: string | undefined;
    onAction: (
      item: HistoryContextMenuItem,
      invocation?: HistoryMenuInvocationContext,
    ) => void;
    onKeyDown: (
      event: KeyboardEvent,
      invocation?: HistoryMenuInvocationContext,
    ) => void;
    onMenuElementChange: (element: HTMLDivElement | null) => void;
  }

  let {
    contextMenu,
    items,
    positionStyle = undefined,
    onAction,
    onKeyDown,
    onMenuElementChange,
  }: HistoryMenuProps = $props();

  let menuAlive = true;
  const capturedMenuToken = untrack(() => contextMenu.menuToken);
  const capturedContextMenu = untrack(() => contextMenu);

  onDestroy(() => {
    menuAlive = false;
  });

  function isCapturedMenuStillCurrent(): boolean {
    return (
      menuAlive &&
      contextMenu.menuToken === capturedMenuToken &&
      contextMenu.entry.oid === capturedContextMenu.entry.oid
    );
  }

  function buildInvocation(): HistoryMenuInvocationContext {
    return {
      menuToken: capturedMenuToken,
      contextMenu: capturedContextMenu,
    };
  }

  function handleItemClick(item: HistoryContextMenuItem): void {
    if (item.disabled || !isCapturedMenuStillCurrent()) {
      return;
    }
    onAction(item, buildInvocation());
  }

  function handleMenuKeyDown(event: KeyboardEvent): void {
    if (!isCapturedMenuStillCurrent()) {
      return;
    }
    onKeyDown(event, buildInvocation());
  }

  let localMenuElement = $state<HTMLDivElement | null>(null);
  let measuredSize = $state<{ width: number; height: number } | null>(null);
  let viewportTick = $state<number>(0);

  function readMeasuredSize(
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

  $effect(() => {
    const el = localMenuElement;
    void contextMenu.clientX;
    void contextMenu.clientY;
    void contextMenu.entry.oid;
    void items.length;
    void viewportTick;

    if (!el) {
      measuredSize = null;
      return;
    }

    const sync = (): void => {
      const next = readMeasuredSize(el);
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

    sync();
    let cancelled = false;
    void tick().then(() => {
      if (!cancelled && localMenuElement === el) {
        sync();
      }
    });
    return () => {
      cancelled = true;
    };
  });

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
      return computeHistoryMenuPositionStyle(contextMenu, {
        items,
        measuredWidth: measuredSize.width,
        measuredHeight: measuredSize.height,
      });
    }
    return (
      computeHistoryMenuPositionStyle(contextMenu, { items }) ?? positionStyle
    );
  });

  function isGroupBoundary(index: number): boolean {
    return index > 0 && items[index].group !== items[index - 1].group;
  }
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
    'history-context-menu',
    effectivePositionStyle !== undefined && 'history-context-menu-floating',
  ]}
  style={effectivePositionStyle}
  role="menu"
  tabindex={-1}
  data-testid="history-context-menu"
  data-history-context-menu="true"
  data-target-oid={contextMenu.entry.oid}
  data-menu-token={capturedMenuToken}
  aria-label={`提交操作菜单：${contextMenu.entry.shortOid}`}
  onkeydown={handleMenuKeyDown}
>
  <div class="history-context-menu-header" data-testid="history-context-menu-header">
    <code class="history-context-menu-sha">{contextMenu.entry.shortOid}</code>
    <span
      class="history-context-menu-subject"
      title={contextMenu.entry.subject}
    >
      {contextMenu.entry.subject || '(无提交说明)'}
    </span>
  </div>

  <div class="history-context-menu-items">
    {#each items as item, idx (item.id)}
      {#if isGroupBoundary(idx)}
        <div class="history-context-separator" role="separator"></div>
      {/if}

      <button
        type="button"
        role="menuitem"
        class={[
          'history-context-item',
          item.destructive && 'history-context-item-destructive',
          item.disabled && 'history-context-item-disabled',
        ]}
        disabled={item.disabled}
        aria-disabled={item.disabled ? 'true' : undefined}
        data-testid={`history-menu-action-${item.id}`}
        data-action={item.id}
        title={item.disabled && item.disabledReason
          ? item.disabledReason
          : (item.description ?? item.label)}
        onclick={() => handleItemClick(item)}
        onkeydown={handleMenuKeyDown}
      >
        <span class="history-context-item-label">{item.label}</span>
        {#if !item.disabled && item.description}
          <span
            class="history-context-hint"
            data-testid={`history-menu-hint-${item.id}`}
          >
            {item.description}
          </span>
        {/if}
        {#if item.disabled && item.disabledReason}
          <span
            class="history-context-reason"
            data-testid={`history-menu-reason-${item.id}`}
          >
            {item.disabledReason}
          </span>
        {/if}
      </button>
    {/each}
  </div>
</div>

<style>
  .history-context-menu {
    position: absolute;
    top: var(--space-3);
    inset-inline-end: var(--space-2);
    z-index: 48;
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

  .history-context-menu-floating {
    position: fixed;
    inset-inline-end: auto;
  }

  .history-context-menu-header {
    display: flex;
    align-items: center;
    gap: var(--space-1-5);
    padding: var(--space-half) var(--space-2) var(--space-1);
    margin-bottom: var(--space-half);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
    min-width: 0;
  }

  .history-context-menu-sha {
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    font-weight: 600;
    color: var(--accent-primary);
    flex-shrink: 0;
  }

  .history-context-menu-subject {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-size: var(--font-size-xs);
    color: var(--text-secondary);
  }

  .history-context-menu-items {
    display: flex;
    flex-direction: column;
    gap: var(--space-hairline);
  }

  .history-context-separator {
    height: var(--space-hairline);
    margin: var(--space-half) var(--space-1);
    background: var(--border-subtle);
  }

  .history-context-item {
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

  .history-context-item:hover:not(:disabled) {
    background: var(--bg-surface-hover);
  }

  .history-context-item:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .history-context-item-destructive:not(:disabled) {
    color: var(--status-error-text);
  }

  .history-context-item-destructive:hover:not(:disabled) {
    background: var(--status-error-bg);
  }

  .history-context-item-disabled,
  .history-context-item:disabled {
    opacity: 0.55;
    color: var(--text-muted);
    cursor: not-allowed;
  }

  .history-context-item-label {
    white-space: nowrap;
  }

  .history-context-hint {
    font-size: var(--font-size-xs);
    color: var(--text-secondary);
    line-height: var(--line-height-base);
    white-space: normal;
  }

  .history-context-reason {
    font-size: var(--font-size-xs);
    color: var(--text-muted);
    line-height: var(--line-height-base);
    white-space: normal;
  }
</style>
