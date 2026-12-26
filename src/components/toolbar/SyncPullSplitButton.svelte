<script lang="ts">
  // Pull 组合操作按钮与策略下拉菜单：主按钮按当前策略执行 Pull，下拉切换 Merge / Rebase 并处理 Escape 与外部点击关闭
  import type { PullStrategy } from '$lib/ipc_m11';
  import { isEventTargetInside } from './Sync.capability';
  import { formatCompactSyncDeltaCount } from './Sync.helpers';
  import {
    PULL_STRATEGY_OPTIONS,
    SYNC_ACTION_IDS,
    type PullStrategyOption,
    type SyncActionCapability,
    type SyncBranchTrackingInfo,
    type SyncOperationKind,
  } from './Sync.types';

  interface SyncPullSplitButtonProps {
    activePullStrategy: PullStrategy;
    activePullOption: PullStrategyOption;
    pullCapability: SyncActionCapability;
    tracking: SyncBranchTrackingInfo;
    isRunning: boolean;
    activeKind: SyncOperationKind | null;
    menuOpen: boolean;
    onPullClick: () => void;
    onMenuOpenChange: (nextOpen: boolean) => void;
    onSelectStrategy: (strategy: PullStrategy) => void;
  }

  let {
    activePullStrategy,
    activePullOption,
    pullCapability,
    tracking,
    isRunning,
    activeKind,
    menuOpen,
    onPullClick,
    onMenuOpenChange,
    onSelectStrategy,
  }: SyncPullSplitButtonProps = $props();

  let pullDropdownRootEl = $state<HTMLDivElement | null>(null);
  let pullToggleBtnEl = $state<HTMLButtonElement | null>(null);

  // Pull 按钮紧凑展示同步落后差值（超 999 折叠为 999+），完整精确数值保留在按钮与徽标的 title / aria-label 中（P2-03）
  const behindDisplayText = $derived<string>(
    formatCompactSyncDeltaCount(tracking.behind),
  );
  const pullAccessibleTitle = $derived<string>(
    tracking.behind > 0
      ? `${pullCapability.title}（当前策略：${activePullOption.shortLabel}，落后上游 ${tracking.behind} 个提交）`
      : `${pullCapability.title}（当前策略：${activePullOption.shortLabel}）`,
  );

  function closeMenu(restoreFocus = false): void {
    if (!menuOpen) {
      return;
    }
    onMenuOpenChange(false);
    if (restoreFocus) {
      pullToggleBtnEl?.focus();
    }
  }

  function handleSelectOption(strategy: PullStrategy): void {
    onSelectStrategy(strategy);
    closeMenu(true);
  }

  // Pull 策略菜单展开时监听 Escape 与外部点击自动关闭
  $effect(() => {
    if (!menuOpen || typeof window === 'undefined') {
      return undefined;
    }
    const handleWindowKeyDown = (event: KeyboardEvent): void => {
      if (event.key === 'Escape') {
        event.preventDefault();
        event.stopPropagation();
        closeMenu(true);
      }
    };
    const handleWindowPointerDown = (event: Event): void => {
      if (!isEventTargetInside(pullDropdownRootEl, event.target)) {
        closeMenu(false);
      }
    };
    window.addEventListener('keydown', handleWindowKeyDown);
    window.addEventListener('pointerdown', handleWindowPointerDown);
    window.addEventListener('click', handleWindowPointerDown);
    return () => {
      window.removeEventListener('keydown', handleWindowKeyDown);
      window.removeEventListener('pointerdown', handleWindowPointerDown);
      window.removeEventListener('click', handleWindowPointerDown);
    };
  });
</script>

<div
  class="sync-pull-split"
  data-testid="sync-pull-split"
  {@attach (node) => {
    pullDropdownRootEl = node;
    return () => {
      pullDropdownRootEl = null;
    };
  }}
>
  <button
    type="button"
    class="sync-btn sync-pull-main-btn"
    data-testid="sync-pull-btn"
    data-action-id={SYNC_ACTION_IDS.PULL}
    data-pull-strategy={activePullStrategy}
    disabled={!pullCapability.enabled}
    aria-disabled={!pullCapability.enabled ? 'true' : undefined}
    aria-busy={isRunning && activeKind === 'pull' ? 'true' : undefined}
    aria-label={pullAccessibleTitle}
    title={pullAccessibleTitle}
    onclick={onPullClick}
  >
    <svg
      class="sync-btn-icon"
      viewBox="0 0 16 16"
      fill="none"
      stroke="currentColor"
      stroke-width="1.5"
      stroke-linecap="round"
      stroke-linejoin="round"
      aria-hidden="true"
    >
      <path d="M8 2.5v9" />
      <path d="M4.75 8.25 8 11.5l3.25-3.25" />
    </svg>
    <span class="sync-btn-label">Pull</span>
    <span
      class="sync-strategy-chip"
      data-testid="sync-pull-strategy-badge"
    >
      {activePullOption.shortLabel}
    </span>
    {#if tracking.behind > 0}
      <span
        class="sync-btn-count"
        data-testid="sync-pull-behind-badge"
        data-behind-count={tracking.behind}
        aria-label={`落后上游 ${tracking.behind} 个提交`}
        title={`落后上游 ${tracking.behind} 个提交`}
      >
        ↓{behindDisplayText}
      </span>
    {/if}
  </button>

  <button
    type="button"
    class={[
      'sync-btn',
      'sync-pull-toggle-btn',
      menuOpen && 'sync-btn-active',
    ]}
    data-testid="sync-pull-strategy-toggle"
    aria-label="选择 Pull 策略"
    aria-haspopup="menu"
    aria-expanded={menuOpen}
    disabled={!tracking.hasRepo || isRunning}
    title="切换 Pull 策略（Merge / Rebase）"
    {@attach (node) => {
      pullToggleBtnEl = node;
      return () => {
        pullToggleBtnEl = null;
      };
    }}
    onclick={() => {
      onMenuOpenChange(!menuOpen);
    }}
  >
    <svg
      class="sync-caret-icon"
      viewBox="0 0 16 16"
      fill="none"
      stroke="currentColor"
      stroke-width="1.6"
      stroke-linecap="round"
      stroke-linejoin="round"
      aria-hidden="true"
    >
      <path d="M4.5 6.25 8 9.75l3.5-3.5" />
    </svg>
  </button>

  {#if menuOpen}
    <div
      class="sync-strategy-menu"
      role="menu"
      aria-label="Pull 策略选择"
      data-testid="sync-pull-strategy-menu"
    >
      <div class="sync-strategy-menu-header">选择 Pull 策略</div>
      {#each PULL_STRATEGY_OPTIONS as option (option.value)}
        <button
          type="button"
          role="menuitemradio"
          aria-checked={activePullStrategy === option.value}
          class={[
            'sync-strategy-option',
            activePullStrategy === option.value && 'sync-strategy-option-selected',
          ]}
          data-testid={`sync-pull-strategy-${option.value}`}
          data-strategy-value={option.value}
          onclick={() => handleSelectOption(option.value)}
        >
          <span class="sync-strategy-option-top">
            <span class="sync-strategy-check" aria-hidden="true">
              {activePullStrategy === option.value ? '✓' : ''}
            </span>
            <span class="sync-strategy-option-label">{option.label}</span>
          </span>
          <span class="sync-strategy-option-desc">{option.description}</span>
        </button>
      {/each}
    </div>
  {/if}
</div>

<style>
  .sync-pull-split {
    position: relative;
    display: inline-flex;
    align-items: stretch;
    flex-shrink: 0;
  }

  .sync-btn {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1);
    height: var(--control-height);
    padding: 0 var(--toolbar-btn-pad-x);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    font-weight: 500;
    cursor: pointer;
    white-space: nowrap;
    flex-shrink: 0;
  }

  .sync-btn-icon {
    width: var(--toolbar-icon-size);
    height: var(--toolbar-icon-size);
    flex-shrink: 0;
    color: var(--text-secondary);
  }

  .sync-caret-icon {
    width: var(--toolbar-badge-icon-size);
    height: var(--toolbar-badge-icon-size);
    flex-shrink: 0;
    color: var(--text-muted);
  }

  .sync-btn:hover:not(:disabled) {
    background: var(--bg-surface-hover);
    border-color: var(--border-strong);
  }

  .sync-btn:focus-visible,
  .sync-strategy-option:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .sync-btn:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }

  .sync-btn-active {
    background: var(--bg-selected);
    border-color: var(--accent-primary);
  }

  .sync-btn-label {
    white-space: nowrap;
    flex-shrink: 0;
  }

  .sync-pull-main-btn {
    border-top-right-radius: 0;
    border-bottom-right-radius: 0;
  }

  .sync-pull-toggle-btn {
    border-top-left-radius: 0;
    border-bottom-left-radius: 0;
    border-left: none;
    padding: var(--space-1) var(--space-1);
  }

  .sync-strategy-chip {
    display: var(--toolbar-decorative-display);
    padding: 0 var(--space-1);
    border-radius: var(--radius-sm);
    background: var(--bg-panel);
    color: var(--text-secondary);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    white-space: nowrap;
    flex-shrink: 0;
  }

  /* 1280px 常规宽窗下收拢 Pull 策略装饰徽标，通过 title 与右侧策略下拉保持完整可达性 */
  @media (max-width: 1320px) {
    .sync-strategy-chip {
      display: none;
    }
  }

  .sync-btn-count {
    font-family: var(--font-mono);
    font-weight: 600;
    color: var(--status-warning-text);
    white-space: nowrap;
    flex-shrink: 0;
  }

  .sync-strategy-menu {
    position: absolute;
    top: calc(100% + var(--space-1));
    right: 0;
    z-index: 40;
    min-width: 230px;
    padding: var(--space-1);
    border: var(--space-hairline) solid var(--border-strong);
    border-radius: var(--radius-md);
    background: var(--bg-panel);
    box-shadow: 0 8px 24px rgba(0, 0, 0, 0.16);
    display: flex;
    flex-direction: column;
    gap: var(--space-half);
  }

  .sync-strategy-menu-header {
    padding: var(--space-half) var(--space-2);
    font-size: var(--font-size-xs);
    font-weight: 600;
    color: var(--text-muted);
    letter-spacing: var(--letter-spacing-heading);
    white-space: nowrap;
  }

  .sync-strategy-option {
    display: flex;
    flex-direction: column;
    align-items: flex-start;
    gap: var(--space-half);
    width: 100%;
    padding: var(--space-1) var(--space-2);
    border: var(--space-hairline) solid transparent;
    border-radius: var(--radius-sm);
    background: transparent;
    color: var(--text-primary);
    text-align: left;
    cursor: pointer;
  }

  .sync-strategy-option:hover {
    background: var(--bg-surface-hover);
  }

  .sync-strategy-option-selected {
    background: var(--bg-selected);
    border-color: var(--accent-primary);
  }

  .sync-strategy-option-top {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1);
    font-weight: 600;
    white-space: nowrap;
  }

  .sync-strategy-check {
    display: inline-block;
    width: 12px;
    color: var(--accent-primary);
    font-family: var(--font-mono);
  }

  .sync-strategy-option-label {
    white-space: nowrap;
  }

  .sync-strategy-option-desc {
    padding-left: 16px;
    color: var(--text-secondary);
    font-size: var(--font-size-xs);
  }
</style>
