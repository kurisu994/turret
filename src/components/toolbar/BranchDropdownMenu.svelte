<script lang="ts">
  // 工具栏分支下拉菜单：展示本地分支列表、HEAD/脏态/ahead-behind 标记、检出报错及新建分支入口
  import type { CommandError } from '$lib/ipc';
  import {
    BRANCH_ACTION_IDS,
    type BranchActionCapability,
    type BranchCurrentSummary,
    type BranchDropdownItem,
  } from './Branch.types';

  interface BranchDropdownMenuProps {
    localBranchItems: readonly BranchDropdownItem[];
    currentSummary: BranchCurrentSummary;
    checkoutCapability: BranchActionCapability;
    newBranchCapability: BranchActionCapability;
    checkingOutBranch: string | null;
    checkoutError: CommandError | null;
    onSelectBranch: (item: BranchDropdownItem) => void;
    onOpenCreateDialog: () => void;
  }

  let {
    localBranchItems,
    currentSummary,
    checkoutCapability,
    newBranchCapability,
    checkingOutBranch,
    checkoutError,
    onSelectBranch,
    onOpenCreateDialog,
  }: BranchDropdownMenuProps = $props();

  /** 判断单条本地分支菜单项是否应禁用（当前 HEAD 或检出能力不可用时禁用） */
  function isItemDisabled(item: BranchDropdownItem): boolean {
    return item.isHead || !checkoutCapability.enabled;
  }
</script>

<div
  class="branch-dropdown-menu"
  role="menu"
  aria-label="本地分支列表与分支操作"
  data-testid="toolbar-branch-dropdown"
>
  <div class="branch-dropdown-header">
    <span>本地分支（{localBranchItems.length}）</span>
    {#if currentSummary.dirty}
      <span
        class="branch-dropdown-dirty-pill"
        data-testid="toolbar-branch-dropdown-dirty"
      >
        工作区有未提交改动
      </span>
    {/if}
  </div>

  {#if checkoutError !== null}
    <div
      class="branch-dropdown-error"
      role="alert"
      data-testid="toolbar-branch-checkout-error"
    >
      [{checkoutError.code}] {checkoutError.message}
    </div>
  {/if}

  <div class="branch-dropdown-list" data-testid="toolbar-branch-list">
    {#if localBranchItems.length === 0}
      <div class="branch-dropdown-empty" data-testid="toolbar-branch-empty">
        暂无本地分支
      </div>
    {:else}
      {#each localBranchItems as item (item.fullName)}
        <button
          type="button"
          role="menuitem"
          class={[
            'branch-dropdown-item',
            item.isHead && 'branch-dropdown-item-head',
          ]}
          data-testid={`toolbar-branch-item-${item.shortName}`}
          data-branch-name={item.shortName}
          data-branch-full-ref={item.fullName}
          data-is-head={item.isHead ? 'true' : 'false'}
          disabled={isItemDisabled(item)}
          aria-disabled={isItemDisabled(item) ? 'true' : undefined}
          title={item.isHead
            ? `当前已检出分支 ${item.shortName}`
            : checkoutCapability.enabled
              ? `检出分支 ${item.shortName}`
              : (checkoutCapability.reason ?? `无法检出 ${item.shortName}`)}
          onclick={() => onSelectBranch(item)}
        >
          <span class="branch-item-main">
            <span class="branch-item-check" aria-hidden="true">
              {item.isHead ? '✓' : ''}
            </span>
            <span class="branch-item-name" title={item.shortName}>
              {item.shortName}
            </span>
            {#if item.isHead}
              <span
                class="branch-head-tag"
                data-testid="toolbar-branch-head-marker"
              >
                HEAD
              </span>
            {/if}
            {#if item.dirty}
              <span
                class="branch-item-dirty-tag"
                data-testid="toolbar-branch-item-dirty"
                title="当前工作区有未提交改动"
              >
                脏
              </span>
            {/if}
          </span>

          <span class="branch-item-meta">
            {#if checkingOutBranch === item.shortName}
              <span class="branch-item-busy">切换中…</span>
            {:else if item.hasAheadBehind && (item.ahead > 0 || item.behind > 0)}
              {#if item.ahead > 0}
                <span class="branch-delta-ahead">↑{item.ahead}</span>
              {/if}
              {#if item.behind > 0}
                <span class="branch-delta-behind">↓{item.behind}</span>
              {/if}
            {/if}
          </span>
        </button>
      {/each}
    {/if}
  </div>

  <div class="branch-dropdown-divider" role="separator"></div>

  <button
    type="button"
    role="menuitem"
    class="branch-new-entry-btn"
    data-testid="toolbar-branch-new-entry"
    data-action-id={BRANCH_ACTION_IDS.NEW}
    disabled={!newBranchCapability.enabled}
    aria-disabled={!newBranchCapability.enabled ? 'true' : undefined}
    title={newBranchCapability.title}
    onclick={onOpenCreateDialog}
  >
    <span>New Branch…</span>
    {#if newBranchCapability.shortcutLabel}
      <kbd class="branch-shortcut-kbd">
        {newBranchCapability.shortcutLabel}
      </kbd>
    {/if}
  </button>
</div>

<style>
  .branch-dropdown-menu {
    position: absolute;
    top: calc(100% + var(--space-1));
    left: 0;
    z-index: 40;
    min-width: 260px;
    max-width: 340px;
    padding: var(--space-1);
    border: var(--space-hairline) solid var(--border-strong);
    border-radius: var(--radius-md);
    background: var(--bg-panel);
    box-shadow: 0 8px 24px rgba(0, 0, 0, 0.16);
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
  }

  .branch-dropdown-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    padding: var(--space-half) var(--space-2);
    color: var(--text-muted);
    font-size: var(--font-size-xs);
    font-weight: 600;
  }

  .branch-dropdown-dirty-pill {
    padding: 0 var(--space-1);
    border-radius: var(--radius-pill);
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
    font-size: var(--font-size-xs);
    white-space: nowrap;
  }

  .branch-dropdown-error {
    padding: var(--space-1) var(--space-2);
    border-radius: var(--radius-sm);
    background: var(--status-error-bg);
    color: var(--status-error-text);
    font-size: var(--font-size-xs);
  }

  .branch-dropdown-list {
    display: flex;
    flex-direction: column;
    gap: var(--space-hairline);
    max-height: 240px;
    overflow-y: auto;
  }

  .branch-dropdown-empty {
    padding: var(--space-2);
    color: var(--text-muted);
    text-align: center;
  }

  .branch-dropdown-item {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    width: 100%;
    padding: var(--space-1) var(--space-2);
    border: var(--space-hairline) solid transparent;
    border-radius: var(--radius-sm);
    background: transparent;
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    text-align: left;
    cursor: pointer;
  }

  .branch-dropdown-item:hover:not(:disabled) {
    background: var(--bg-surface-hover);
  }

  .branch-dropdown-item:focus-visible,
  .branch-new-entry-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .branch-dropdown-item:disabled {
    cursor: default;
  }

  .branch-dropdown-item-head {
    background: var(--bg-selected);
    border-color: var(--accent-primary);
    font-weight: 600;
  }

  .branch-item-main {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1);
    min-width: 0;
    flex: 1;
  }

  .branch-item-check {
    display: inline-block;
    width: 12px;
    color: var(--accent-primary);
    font-family: var(--font-mono);
    flex-shrink: 0;
  }

  .branch-item-name {
    font-family: var(--font-mono);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .branch-head-tag,
  .branch-item-dirty-tag {
    padding: 0 var(--space-1);
    border-radius: var(--radius-pill);
    font-size: var(--font-size-xs);
    font-weight: 600;
    white-space: nowrap;
    flex-shrink: 0;
  }

  .branch-head-tag {
    background: var(--bg-panel);
    color: var(--accent-primary);
    border: var(--space-hairline) solid var(--accent-primary);
  }

  .branch-item-dirty-tag {
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
  }

  .branch-item-meta {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    flex-shrink: 0;
  }

  .branch-delta-ahead {
    color: var(--accent-primary);
  }

  .branch-delta-behind {
    color: var(--status-warning-text);
  }

  .branch-item-busy {
    color: var(--text-muted);
    font-family: var(--font-sans);
  }

  .branch-dropdown-divider {
    height: var(--space-hairline);
    background: var(--border-subtle);
  }

  .branch-new-entry-btn {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    width: 100%;
    padding: var(--space-1) var(--space-2);
    border: var(--space-hairline) solid transparent;
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    font-weight: 600;
    cursor: pointer;
    white-space: nowrap;
  }

  .branch-new-entry-btn:hover:not(:disabled) {
    background: var(--bg-surface-hover);
    border-color: var(--border-strong);
  }

  .branch-new-entry-btn:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }

  .branch-shortcut-kbd {
    padding: 0 var(--space-1);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-panel);
    color: var(--text-muted);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
  }
</style>
