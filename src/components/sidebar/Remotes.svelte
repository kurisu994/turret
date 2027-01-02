<script module lang="ts">
  // 导出 REMOTES 区块纯模型、校验函数与类型，便于父组件与单元测试直接复用
  export {
    buildRemoteContextMenuItems,
    formatRemoteSourceScopeLabel,
    resolveExplicitPushUrlEntries,
    resolveFetchUrlEntries,
    validateRemoteAddDraft,
    validateRemoteEditDraft,
    validateRemoteRenameDraft,
    type RemoteAddValidationResult,
    type RemoteContextActionId,
    type RemoteContextMenuItem,
    type RemoteDialogMode,
    type RemoteDialogRequest,
    type RemoteEditValidationResult,
    type RemoteRenameValidationResult,
  } from './remotes-model';
</script>

<script lang="ts">
  // 侧边栏 REMOTES 区块组件（12D.3）：
  // - 展示已配置远端列表、Fetch/Push URL 与快捷/右键管理入口（由 RemoteItemCard / RemoteContextMenu 承接渲染）；
  // - 同时保留内嵌 Branches(mode='remote') 远端追踪分支树，100% 向下兼容既有远端分支浏览、检出与创建跟踪分支能力。
  import { untrack } from 'svelte';
  import type { HeadKind, RemoteEntry } from '$lib/ipc';
  import type { RefEntry, RefTreeSnapshot } from '$lib/ipc_m11';
  import Branches from './Branches.svelte';
  import RemoteContextMenu from './RemoteContextMenu.svelte';
  import RemoteItemCard from './RemoteItemCard.svelte';
  import {
    claimActiveBranchContextMenu,
    isEventInsideMenu,
    releaseActiveBranchContextMenu,
  } from './branches-menu';
  import type {
    BranchContextActionEvent,
    BranchSelectionEvent,
  } from './branches-types';
  import {
    buildRemoteContextMenuItems,
    type RemoteContextActionId,
    type RemoteContextMenuItem,
  } from './remotes-model';

  interface RemotesProps {
    refTree?: RefTreeSnapshot | null;
    fallbackRemoteBranchEntries?: readonly RefEntry[];
    /** 来自 repoListRemotes 的权威远端列表；为 null/undefined 时仅展示兼容远端分支树 */
    remoteEntries?: readonly RemoteEntry[] | null;
    remotesLoading?: boolean;
    remotesError?: string | null;
    headKind?: HeadKind | null;
    headOid?: string | null;
    headBranch?: string | null;
    selectedRef?: string | null;
    isBusy?: boolean;
    disabled?: boolean;
    disabledReason?: string | null;
    onToggleCollapse?: (nodeId: string, collapsed: boolean) => void;
    onBrowseRef?: (event: BranchSelectionEvent) => void;
    onCheckoutRef?: (event: BranchSelectionEvent) => void;
    onBranchContextAction?: (event: BranchContextActionEvent) => void;
    onCreateTrackingBranch?: (entry: RefEntry) => void;
    onNewBranchFrom?: (entry: RefEntry) => void;
    onRenameBranch?: (entry: RefEntry) => void;
    onDeleteBranch?: (entry: RefEntry) => void;
    onMergeIntoCurrent?: (entry: RefEntry) => void;
    onRebaseCurrentOnto?: (entry: RefEntry) => void;
    onAddRemote?: () => void;
    onEditRemote?: (remote: RemoteEntry) => void;
    onRenameRemote?: (remote: RemoteEntry) => void;
    onDeleteRemote?: (remote: RemoteEntry) => void;
    onPruneRemote?: (remote: RemoteEntry) => void;
    onRefreshRemotes?: () => void;
  }

  let {
    refTree = null,
    fallbackRemoteBranchEntries = [],
    remoteEntries = null,
    remotesLoading = false,
    remotesError = null,
    headKind = null,
    headOid = null,
    headBranch = null,
    selectedRef = null,
    isBusy = false,
    disabled = false,
    disabledReason = null,
    onToggleCollapse = undefined,
    onBrowseRef = undefined,
    onCheckoutRef = undefined,
    onBranchContextAction = undefined,
    onCreateTrackingBranch = undefined,
    onNewBranchFrom = undefined,
    onRenameBranch = undefined,
    onDeleteBranch = undefined,
    onMergeIntoCurrent = undefined,
    onRebaseCurrentOnto = undefined,
    onAddRemote = undefined,
    onEditRemote = undefined,
    onRenameRemote = undefined,
    onDeleteRemote = undefined,
    onPruneRemote = undefined,
    onRefreshRemotes = undefined,
  }: RemotesProps = $props();

  const menuInstanceId = Symbol('remotes-context-menu');

  let contextMenu = $state<{
    readonly remote: RemoteEntry;
    readonly clientX: number;
    readonly clientY: number;
  } | null>(null);
  let menuElement = $state<HTMLDivElement | null>(null);
  let expandedRemoteMap = $state<Record<string, boolean>>({});

  const hasRemoteManagement = $derived<boolean>(
    remoteEntries !== null ||
      onAddRemote !== undefined ||
      onEditRemote !== undefined ||
      onRenameRemote !== undefined ||
      onDeleteRemote !== undefined ||
      onPruneRemote !== undefined,
  );
  const effectiveRemotes = $derived<readonly RemoteEntry[]>(remoteEntries ?? []);
  const hasRemoteBranches = $derived<boolean>(
    refTree !== null && refTree !== undefined
      ? refTree.remoteBranches.length > 0
      : fallbackRemoteBranchEntries.length > 0,
  );
  const writeDisabled = $derived<boolean>(isBusy || disabled);

  const contextMenuItems = $derived<readonly RemoteContextMenuItem[]>(
    contextMenu === null
      ? []
      : buildRemoteContextMenuItems(contextMenu.remote, {
          isBusy,
          disabled,
          disabledReason,
        }),
  );

  const contextMenuStyle = $derived.by<string | undefined>(() => {
    if (
      contextMenu === null ||
      (contextMenu.clientX <= 0 && contextMenu.clientY <= 0)
    ) {
      return undefined;
    }
    const vw =
      typeof window !== 'undefined' && Number.isFinite(window.innerWidth)
        ? window.innerWidth
        : 1200;
    const vh =
      typeof window !== 'undefined' && Number.isFinite(window.innerHeight)
        ? window.innerHeight
        : 800;
    const left = Math.max(8, Math.min(contextMenu.clientX, Math.max(8, vw - 260)));
    const top = Math.max(8, Math.min(contextMenu.clientY, Math.max(8, vh - 220)));
    return `left: ${Math.round(left)}px; top: ${Math.round(top)}px;`;
  });

  function closeContextMenu(): void {
    releaseActiveBranchContextMenu(menuInstanceId);
    contextMenu = null;
  }

  // 切仓或目标远端被删除/重命名时自动关闭旧上下文菜单，杜绝跨仓或旧名误操作
  let lastRepoId: string | null | undefined = undefined;
  $effect(() => {
    const nextRepoId = refTree?.repoId ?? null;
    if (lastRepoId !== undefined && nextRepoId !== lastRepoId) {
      untrack(() => {
        closeContextMenu();
        expandedRemoteMap = {};
      });
    }
    lastRepoId = nextRepoId;
  });

  $effect(() => {
    const list = effectiveRemotes;
    const activeMenu = untrack(() => contextMenu);
    if (activeMenu === null) {
      return;
    }
    const latest = list.find((item) => item.name === activeMenu.remote.name);
    if (!latest) {
      untrack(() => {
        closeContextMenu();
      });
    } else if (latest !== activeMenu.remote) {
      untrack(() => {
        contextMenu = { ...activeMenu, remote: latest };
      });
    }
  });

  $effect(() => {
    if (
      contextMenu === null ||
      typeof window === 'undefined' ||
      typeof window.addEventListener !== 'function'
    ) {
      return;
    }
    const handleKeyDown = (event: KeyboardEvent): void => {
      if (event.key === 'Escape') {
        event.preventDefault?.();
        closeContextMenu();
      }
    };
    const handleOutside = (event: Event): void => {
      if (!isEventInsideMenu(event, menuElement)) {
        closeContextMenu();
      }
    };
    window.addEventListener('keydown', handleKeyDown);
    window.addEventListener('mousedown', handleOutside);
    window.addEventListener('pointerdown', handleOutside);
    window.addEventListener('contextmenu', handleOutside, true);
    return () => {
      window.removeEventListener('keydown', handleKeyDown);
      window.removeEventListener('mousedown', handleOutside);
      window.removeEventListener('pointerdown', handleOutside);
      window.removeEventListener('contextmenu', handleOutside, true);
      releaseActiveBranchContextMenu(menuInstanceId);
    };
  });

  function isRemoteDetailsExpanded(remoteName: string): boolean {
    return expandedRemoteMap[remoteName] !== false;
  }

  function toggleRemoteDetails(remoteName: string): void {
    expandedRemoteMap = {
      ...expandedRemoteMap,
      [remoteName]: !isRemoteDetailsExpanded(remoteName),
    };
  }

  function openContextMenuForRemote(
    remote: RemoteEntry,
    clientX: number,
    clientY: number,
  ): void {
    claimActiveBranchContextMenu(menuInstanceId, () => {
      contextMenu = null;
    });
    contextMenu = { remote, clientX, clientY };
  }

  function dispatchRemoteAction(
    actionId: RemoteContextActionId,
    remote: RemoteEntry,
  ): void {
    closeContextMenu();
    if (writeDisabled) {
      return;
    }
    switch (actionId) {
      case 'edit':
        onEditRemote?.(remote);
        break;
      case 'rename':
        onRenameRemote?.(remote);
        break;
      case 'prune':
        onPruneRemote?.(remote);
        break;
      case 'delete':
        onDeleteRemote?.(remote);
        break;
    }
  }
</script>

<div class="remotes-panel" data-testid="remotes-panel">
  {#if hasRemoteManagement}
    <div class="remotes-toolbar" data-testid="remotes-toolbar">
      <span class="remotes-toolbar-meta" data-testid="remotes-count-meta">
        {#if remotesLoading && effectiveRemotes.length === 0}
          正在加载远端配置…
        {:else if effectiveRemotes.length > 0}
          共 {effectiveRemotes.length} 个远端
        {:else}
          未配置远端
        {/if}
      </span>
      <div class="remotes-toolbar-actions">
        {#if onRefreshRemotes !== undefined}
          <button
            type="button"
            class="remotes-icon-btn"
            data-testid="remotes-refresh-btn"
            title="刷新远端配置列表"
            aria-label="刷新远端配置列表"
            disabled={remotesLoading}
            onclick={() => onRefreshRemotes?.()}
          >
            刷新
          </button>
        {/if}
        {#if onAddRemote !== undefined}
          <button
            type="button"
            class="remotes-add-btn"
            data-testid="remotes-add-btn"
            title={writeDisabled
              ? (disabledReason ?? '当前不可添加远端')
              : '添加新的远端仓库配置'}
            disabled={writeDisabled}
            onclick={() => onAddRemote?.()}
          >
            + 添加远端
          </button>
        {/if}
      </div>
    </div>

    {#if remotesError}
      <div class="remotes-error-banner" role="alert" data-testid="remotes-error-banner">
        <span>{remotesError}</span>
        {#if onRefreshRemotes !== undefined}
          <button
            type="button"
            class="remotes-inline-link"
            data-testid="remotes-error-retry-btn"
            onclick={() => onRefreshRemotes?.()}
          >
            重试
          </button>
        {/if}
      </div>
    {/if}

    {#if effectiveRemotes.length > 0}
      <ul class="remotes-list" role="list" data-testid="remotes-list">
        {#each effectiveRemotes as remote (remote.name)}
          <RemoteItemCard
            {remote}
            expanded={isRemoteDetailsExpanded(remote.name)}
            {writeDisabled}
            hasEditHandler={onEditRemote !== undefined}
            hasPruneHandler={onPruneRemote !== undefined}
            onToggleDetails={toggleRemoteDetails}
            onEdit={(target) => dispatchRemoteAction('edit', target)}
            onPrune={(target) => dispatchRemoteAction('prune', target)}
            onOpenMenu={openContextMenuForRemote}
          />
        {/each}
      </ul>
    {:else if !remotesLoading && !hasRemoteBranches}
      <div class="remotes-empty-state" data-testid="remotes-empty-state">
        <p class="remotes-empty-text">当前仓库尚未配置任何远端（No remotes configured）。</p>
        {#if onAddRemote !== undefined}
          <button
            type="button"
            class="remotes-add-btn"
            data-testid="remotes-empty-add-btn"
            disabled={writeDisabled}
            onclick={() => onAddRemote?.()}
          >
            立即添加远端
          </button>
        {/if}
      </div>
    {/if}
  {/if}

  {#if !hasRemoteManagement || hasRemoteBranches || (remoteEntries === null && !hasRemoteBranches)}
    <div class="remotes-branches-tree" data-testid="remotes-branches-tree">
      {#key refTree?.repoId ?? '__no_repo__'}
        <Branches
          snapshot={refTree ?? null}
          branches={refTree !== null && refTree !== undefined ? undefined : fallbackRemoteBranchEntries}
          mode="remote"
          {headKind}
          {headOid}
          {headBranch}
          {selectedRef}
          showSectionHeader={false}
          showStatusMeta={false}
          {isBusy}
          {disabled}
          emptyText="No remotes configured"
          treeTestIdPrefix="remotes-tree"
          {onToggleCollapse}
          {onBrowseRef}
          {onCheckoutRef}
          onContextAction={onBranchContextAction}
          {onCreateTrackingBranch}
          {onNewBranchFrom}
          {onRenameBranch}
          {onDeleteBranch}
          {onMergeIntoCurrent}
          {onRebaseCurrentOnto}
        />
      {/key}
    </div>
  {/if}

  {#if contextMenu !== null}
    <RemoteContextMenu
      remote={contextMenu.remote}
      items={contextMenuItems}
      menuStyle={contextMenuStyle}
      onMenuElementMount={(el) => {
        menuElement = el;
      }}
      onSelectAction={dispatchRemoteAction}
    />
  {/if}
</div>

<style>
  .remotes-panel {
    position: relative;
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
    min-width: 0;
  }

  .remotes-toolbar {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-1);
    padding: 0 var(--sidebar-row-pad-end) var(--space-half) var(--space-1);
    min-width: 0;
  }

  .remotes-toolbar-meta {
    font-size: var(--font-size-xs);
    color: var(--text-muted);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .remotes-toolbar-actions {
    display: flex;
    align-items: center;
    gap: var(--space-1);
    flex-shrink: 0;
  }

  .remotes-add-btn,
  .remotes-icon-btn {
    padding: var(--space-half) var(--space-1-5);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    cursor: pointer;
    white-space: nowrap;
  }

  .remotes-add-btn:hover:not(:disabled),
  .remotes-icon-btn:hover:not(:disabled) {
    background: var(--bg-surface-hover);
    border-color: var(--border-strong);
  }

  .remotes-add-btn:focus-visible,
  .remotes-icon-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .remotes-add-btn:disabled,
  .remotes-icon-btn:disabled {
    opacity: 0.5;
    cursor: not-allowed;
  }

  .remotes-error-banner {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-1);
    padding: var(--space-1) var(--space-2);
    border: var(--space-hairline) solid var(--branch-notice-error-border);
    border-radius: var(--radius-sm);
    background: var(--branch-notice-error-bg);
    color: var(--branch-notice-error-text);
    font-size: var(--font-size-xs);
  }

  .remotes-inline-link {
    border: none;
    background: transparent;
    color: inherit;
    text-decoration: underline;
    font-size: var(--font-size-xs);
    cursor: pointer;
    flex-shrink: 0;
  }

  .remotes-list {
    list-style: none;
    margin: 0;
    padding: 0;
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
  }

  .remotes-empty-state {
    display: flex;
    flex-direction: column;
    align-items: flex-start;
    gap: var(--space-1);
    padding: var(--space-1) var(--space-2);
  }

  .remotes-empty-text {
    margin: 0;
    color: var(--text-muted);
    font-size: var(--font-size-xs);
  }

  .remotes-branches-tree {
    min-width: 0;
  }
</style>
