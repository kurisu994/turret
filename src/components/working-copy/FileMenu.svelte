<script lang="ts">
  // Working Copy 文件右键上下文菜单浮层（12B.3）：
  // - 视口边界自动翻转与实测宽高重钳位；
  // - 完整 ARIA role="menu" / role="menuitem" 与键盘方向键 / Home / End / Escape 导航；
  // - 展示 Stage/Unstage、Discard 两步流入口、.gitignore 三粒度（含已追踪保护提示）、复制相对/绝对路径与外部编辑器打开；
  // - 按 Wave 2B 拍板范围，不渲染 Reveal 项。
  import { onDestroy, tick, untrack } from 'svelte';
  import {
    computeFileMenuPositionStyle,
    type FileContextMenuItem,
    type FileContextMenuState,
    type FileMenuInvocationContext,
  } from './fileMenuModel';

  interface FileMenuProps {
    /** 当前右键打开的文件目标与坐标 */
    contextMenu: FileContextMenuState;
    /** 当前菜单动作项列表 */
    items: readonly FileContextMenuItem[];
    /** 已追踪文件执行 Ignore 时的中文保护提示（非空时在 Ignore 分组顶部醒目展示） */
    trackedIgnoreNotice?: string | null;
    /** 初始估算定位样式 */
    positionStyle?: string | undefined;
    /** 触发菜单动作回调（显式携带打开当次不可变令牌与目标上下文，防旧监听器错派，R3-P1-01） */
    onAction: (
      item: FileContextMenuItem,
      invocation?: FileMenuInvocationContext,
    ) => void;
    /** 菜单键盘导航与 Escape 回调 */
    onKeyDown: (
      event: KeyboardEvent,
      invocation?: FileMenuInvocationContext,
    ) => void;
    /** 暴露菜单 DOM 节点供外部点击检测与焦点管理 */
    onMenuElementChange: (element: HTMLDivElement | null) => void;
  }

  let {
    contextMenu,
    items,
    trackedIgnoreNotice = null,
    positionStyle = undefined,
    onAction,
    onKeyDown,
    onMenuElementChange,
  }: FileMenuProps = $props();

  // 非响应式存活标记与打开当次冻结令牌快照：卸载或目标切换后立即作废旧按钮/键盘监听器（R3-P1-01）
  let menuAlive = true;
  const capturedMenuToken = untrack(() => contextMenu.menuToken ?? '');
  const capturedContextMenu = untrack(() => contextMenu);

  onDestroy(() => {
    menuAlive = false;
  });

  function isCapturedMenuStillCurrent(): boolean {
    if (
      !menuAlive ||
      contextMenu === null ||
      contextMenu === undefined ||
      contextMenu.entry === null ||
      contextMenu.entry === undefined
    ) {
      return false;
    }
    return (
      (contextMenu.menuToken ?? '') === capturedMenuToken &&
      contextMenu.entry.repoPath === capturedContextMenu.entry.repoPath
    );
  }

  function buildCapturedInvocation(): FileMenuInvocationContext {
    return {
      menuToken: capturedMenuToken,
      contextMenu: capturedContextMenu,
    };
  }

  function handleMenuItemClick(item: FileContextMenuItem): void {
    if (item.disabled || !isCapturedMenuStillCurrent()) {
      return;
    }
    onAction(item, buildCapturedInvocation());
  }

  function handleMenuKeyDown(event: KeyboardEvent): void {
    if (!isCapturedMenuStillCurrent()) {
      return;
    }
    onKeyDown(event, buildCapturedInvocation());
  }

  let localMenuElement = $state<HTMLDivElement | null>(null);
  let measuredSize = $state<{ width: number; height: number } | null>(null);
  let viewportTick = $state<number>(0);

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

  // 菜单挂载、目标变化或视口缩放后按实测宽高重新钳位，防止超出视口边界
  $effect(() => {
    const el = localMenuElement;
    void contextMenu.clientX;
    void contextMenu.clientY;
    void contextMenu.entry.repoPath;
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
      return computeFileMenuPositionStyle(contextMenu, {
        items,
        hasTrackedIgnoreNotice: trackedIgnoreNotice !== null,
        measuredWidth: measuredSize.width,
        measuredHeight: measuredSize.height,
      });
    }
    return (
      computeFileMenuPositionStyle(contextMenu, {
        items,
        hasTrackedIgnoreNotice: trackedIgnoreNotice !== null,
      }) ?? positionStyle
    );
  });

  function isGroupBoundary(index: number): boolean {
    return index > 0 && items[index].group !== items[index - 1].group;
  }

  function isFirstIgnoreItem(index: number): boolean {
    return (
      items[index].group === 'ignore' &&
      (index === 0 || items[index - 1].group !== 'ignore')
    );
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
    'file-context-menu',
    effectivePositionStyle !== undefined && 'file-context-menu-floating',
  ]}
  style={effectivePositionStyle}
  role="menu"
  tabindex={-1}
  data-testid="file-context-menu"
  data-file-context-menu="true"
  data-target-path={contextMenu.entry.repoPath}
  data-menu-token={capturedMenuToken || undefined}
  aria-label={`文件操作菜单：${contextMenu.entry.displayPath}`}
  onkeydown={handleMenuKeyDown}
>
  <div class="file-context-menu-header" data-testid="file-context-menu-header">
    <span class="file-context-menu-target" title={contextMenu.entry.displayPath}>
      {contextMenu.entry.displayPath}
    </span>
  </div>

  <div class="file-context-menu-items">
    {#each items as item, idx (item.id)}
      {#if isGroupBoundary(idx)}
        <div class="file-context-separator" role="separator"></div>
      {/if}

      {#if isFirstIgnoreItem(idx) && trackedIgnoreNotice !== null}
        <div
          class="file-context-tracked-notice"
          role="note"
          data-testid="file-menu-ignore-tracked-notice"
        >
          {trackedIgnoreNotice}
        </div>
      {/if}

      <button
        type="button"
        role="menuitem"
        class={[
          'file-context-item',
          item.destructive && 'file-context-item-destructive',
          item.disabled && 'file-context-item-disabled',
        ]}
        disabled={item.disabled}
        aria-disabled={item.disabled ? 'true' : undefined}
        data-testid={`file-menu-action-${item.id}`}
        data-action={item.id}
        data-ignore-mode={item.ignoreMode ?? undefined}
        data-expected-rule={item.expectedRule ?? undefined}
        title={item.disabled && item.disabledReason
          ? item.disabledReason
          : (item.description ?? item.label)}
        onclick={() => handleMenuItemClick(item)}
        onkeydown={handleMenuKeyDown}
      >
        <span class="file-context-item-label">{item.label}</span>
        {#if !item.disabled && item.description}
          <span
            class="file-context-hint"
            data-testid={`file-menu-hint-${item.id}`}
          >
            {item.description}
          </span>
        {/if}
        {#if item.disabled && item.disabledReason}
          <span
            class="file-context-reason"
            data-testid={`file-menu-reason-${item.id}`}
          >
            {item.disabledReason}
          </span>
        {/if}
      </button>
    {/each}
  </div>
</div>

<style>
  .file-context-menu {
    position: absolute;
    top: var(--space-3);
    inset-inline-end: var(--space-1);
    z-index: 45;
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

  .file-context-menu-floating {
    position: fixed;
    inset-inline-end: auto;
  }

  .file-context-menu-header {
    display: flex;
    align-items: center;
    padding: var(--space-half) var(--space-2) var(--space-1);
    margin-bottom: var(--space-half);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
    min-width: 0;
  }

  .file-context-menu-target {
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

  .file-context-menu-items {
    display: flex;
    flex-direction: column;
    gap: var(--space-hairline);
  }

  .file-context-separator {
    height: var(--space-hairline);
    margin: var(--space-half) var(--space-1);
    background: var(--border-subtle);
  }

  .file-context-tracked-notice {
    margin: var(--space-half) var(--space-1);
    padding: var(--space-1) var(--space-1-5);
    border: var(--space-hairline) solid var(--branch-notice-warning-border);
    border-radius: var(--radius-sm);
    background: var(--branch-notice-warning-bg);
    color: var(--branch-notice-warning-text);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    line-height: var(--line-height-base);
    white-space: normal;
  }

  .file-context-item {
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

  .file-context-item:hover:not(:disabled) {
    background: var(--bg-surface-hover);
  }

  .file-context-item:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .file-context-item-destructive:not(:disabled) {
    color: var(--status-error-text);
  }

  .file-context-item-destructive:hover:not(:disabled) {
    background: var(--status-error-bg);
  }

  .file-context-item-disabled,
  .file-context-item:disabled {
    opacity: 0.55;
    color: var(--text-muted);
    cursor: not-allowed;
  }

  .file-context-item-label {
    white-space: nowrap;
  }

  .file-context-hint {
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    color: var(--text-secondary);
    line-height: var(--line-height-base);
    word-break: break-all;
    white-space: normal;
  }

  .file-context-reason {
    font-size: var(--font-size-xs);
    color: var(--text-muted);
    line-height: var(--line-height-base);
    white-space: normal;
  }
</style>
