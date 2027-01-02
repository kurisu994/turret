<script module lang="ts">
  // 导出 TAGS 区块纯模型、格式化器与校验函数，便于父组件与单元测试直接复用
  export {
    buildTagContextMenuItems,
    buildTagCreateTargetOptions,
    buildTagPresetFromCommit,
    formatTagKindLabel,
    formatTagPushRefStatus,
    formatTagSignatureBadge,
    formatTagTimestamp,
    getReadOnlyTagReason,
    isTagEntryReadOnly,
    isUnwritableNonUtf8TagName,
    resolveRemoteSinglePushUrl,
    validateTagCreateDraft,
    type RemotePushTargetResolution,
    type TagContextActionId,
    type TagContextMenuItem,
    type TagCreateTargetOption,
    type TagCreateTargetPreset,
    type TagCreateValidationResult,
    type TagDialogMode,
    type TagDialogRequest,
  } from './tags-model';
</script>

<script lang="ts">
  // 侧边栏 TAGS 区块组件（12E.2）：
  // - 当来自 repoListTags 的权威 tagEntries 可用时，委托 TagItemCard / TagContextMenu 渲染丰富标签列表；
  // - 严格禁止对非 UTF-8 不可写标签执行检出、推送或删除；
  // - 当未提供 tagEntries（或处于旧测试兼容降级态）时，无缝回退至 Branches(mode='tags') 保持 100% 向下兼容。
  import { untrack } from 'svelte';
  import type { HeadKind, TagEntry } from '$lib/ipc';
  import type { RefEntry, RefTreeSnapshot } from '$lib/ipc_m11';
  import Branches from './Branches.svelte';
  import TagContextMenu from './TagContextMenu.svelte';
  import TagItemCard from './TagItemCard.svelte';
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
    buildTagContextMenuItems,
    isTagEntryReadOnly,
    type TagContextActionId,
    type TagContextMenuItem,
  } from './tags-model';

  interface TagsProps {
    refTree?: RefTreeSnapshot | null;
    fallbackTagEntries?: readonly RefEntry[];
    /** 来自 repoListTags 的权威标签元数据列表；为 null 时回退兼容 Branches(mode='tags') */
    tagEntries?: readonly TagEntry[] | null;
    tagsLoading?: boolean;
    tagsError?: string | null;
    verifySignatures?: boolean;
    hasRemotes?: boolean;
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
    onCreateTag?: () => void;
    onCheckoutTag?: (tag: TagEntry) => void;
    onDeleteTagLocal?: (tag: TagEntry) => void;
    onPushTagSingle?: (tag: TagEntry) => void;
    onPushTagsAll?: () => void;
    onDeleteTagRemote?: (tag: TagEntry) => void;
    onToggleVerifySignatures?: (nextVerify: boolean) => void;
    onRefreshTags?: () => void;
  }

  let {
    refTree = null,
    fallbackTagEntries = [],
    tagEntries = null,
    tagsLoading = false,
    tagsError = null,
    verifySignatures = false,
    hasRemotes = true,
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
    onCreateTag = undefined,
    onCheckoutTag = undefined,
    onDeleteTagLocal = undefined,
    onPushTagSingle = undefined,
    onPushTagsAll = undefined,
    onDeleteTagRemote = undefined,
    onToggleVerifySignatures = undefined,
    onRefreshTags = undefined,
  }: TagsProps = $props();

  const menuInstanceId = Symbol('tags-context-menu');

  let contextMenu = $state<{
    readonly tag: TagEntry;
    readonly clientX: number;
    readonly clientY: number;
  } | null>(null);
  let menuElement = $state<HTMLDivElement | null>(null);

  const hasRichTags = $derived<boolean>(tagEntries !== null);
  const effectiveTags = $derived<readonly TagEntry[]>(tagEntries ?? []);
  const hasTagManagement = $derived<boolean>(
    hasRichTags ||
      onCreateTag !== undefined ||
      onPushTagsAll !== undefined ||
      onDeleteTagLocal !== undefined ||
      onDeleteTagRemote !== undefined,
  );
  const writableTagCount = $derived<number>(
    effectiveTags.filter((tag) => !isTagEntryReadOnly(tag)).length,
  );
  const hasReadOnlyTags = $derived<boolean>(
    effectiveTags.some((tag) => isTagEntryReadOnly(tag)),
  );
  const writeDisabled = $derived<boolean>(isBusy || disabled);
  const canCreateTag = $derived<boolean>(
    !writeDisabled && headKind !== 'Unborn' && onCreateTag !== undefined,
  );
  const canPushAllTags = $derived<boolean>(
    !writeDisabled &&
      hasRemotes &&
      writableTagCount > 0 &&
      !hasReadOnlyTags &&
      onPushTagsAll !== undefined,
  );

  const contextMenuItems = $derived<readonly TagContextMenuItem[]>(
    contextMenu === null
      ? []
      : buildTagContextMenuItems(contextMenu.tag, {
          isBusy,
          disabled,
          disabledReason,
          hasRemotes,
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
    const top = Math.max(8, Math.min(contextMenu.clientY, Math.max(8, vh - 260)));
    return `left: ${Math.round(left)}px; top: ${Math.round(top)}px;`;
  });

  function closeContextMenu(): void {
    releaseActiveBranchContextMenu(menuInstanceId);
    contextMenu = null;
  }

  // 切仓或目标标签删除/更新时清理旧上下文菜单
  let lastRepoId: string | null | undefined = undefined;
  $effect(() => {
    const nextRepoId = refTree?.repoId ?? null;
    if (lastRepoId !== undefined && nextRepoId !== lastRepoId) {
      untrack(() => {
        closeContextMenu();
      });
    }
    lastRepoId = nextRepoId;
  });

  // 切仓、标签被删除或目标/对象 OID 发生变更时立即关闭已打开的右键菜单（W4B-R1-P1-02：禁止静默替换为新 OID）
  $effect(() => {
    const list = effectiveTags;
    const active = untrack(() => contextMenu);
    if (active === null) {
      return;
    }
    const latest = list.find((item) => item.fullName === active.tag.fullName);
    if (
      !latest ||
      latest.name !== active.tag.name ||
      latest.kind !== active.tag.kind ||
      latest.objectOid !== active.tag.objectOid ||
      latest.targetOid !== active.tag.targetOid
    ) {
      untrack(() => {
        closeContextMenu();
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

  function toRefEntry(tag: TagEntry): RefEntry {
    return {
      fullName: tag.fullName,
      shortName: tag.name,
      kind: 'Tag',
      targetOid: tag.targetOid,
      isHead: false,
      upstreamFullName: null,
      aheadBehind: null,
      remoteName: null,
    };
  }

  function isTagSelected(tag: TagEntry): boolean {
    if (!selectedRef) {
      return false;
    }
    return selectedRef === tag.fullName || selectedRef === tag.name;
  }

  function handleTagClick(tag: TagEntry): void {
    closeContextMenu();
    if (isTagEntryReadOnly(tag)) {
      return;
    }
    onBrowseRef?.({
      entry: toRefEntry(tag),
      refName: tag.fullName,
      shortName: tag.name,
      intent: 'BrowseHistory',
      source: 'click',
    });
  }

  function handleTagDoubleClick(tag: TagEntry): void {
    closeContextMenu();
    if (writeDisabled || isTagEntryReadOnly(tag)) {
      return;
    }
    if (onCheckoutTag !== undefined) {
      onCheckoutTag(tag);
      return;
    }
    onCheckoutRef?.({
      entry: toRefEntry(tag),
      refName: tag.fullName,
      shortName: tag.name,
      intent: 'Checkout',
      source: 'double_click',
    });
  }

  function openContextMenuForTag(
    tag: TagEntry,
    clientX: number,
    clientY: number,
  ): void {
    claimActiveBranchContextMenu(menuInstanceId, () => {
      contextMenu = null;
    });
    contextMenu = { tag, clientX, clientY };
  }

  function dispatchTagAction(actionId: TagContextActionId, tag: TagEntry): void {
    closeContextMenu();
    if (isTagEntryReadOnly(tag)) {
      return;
    }
    // W4B-R1-P1-02：派发前二次校验当前权威标签列表，若同名标签已删除或 objectOid/targetOid 漂移则中止操作
    if (hasRichTags) {
      const latest = effectiveTags.find(
        (item) => item.fullName === tag.fullName,
      );
      if (
        !latest ||
        latest.objectOid !== tag.objectOid ||
        latest.targetOid !== tag.targetOid
      ) {
        return;
      }
    }
    if (actionId === 'browse') {
      handleTagClick(tag);
      return;
    }
    if (writeDisabled) {
      return;
    }
    switch (actionId) {
      case 'checkout':
        if (onCheckoutTag !== undefined) {
          onCheckoutTag(tag);
        } else {
          onCheckoutRef?.({
            entry: toRefEntry(tag),
            refName: tag.fullName,
            shortName: tag.name,
            intent: 'Checkout',
            source: 'context_menu',
          });
        }
        break;
      case 'push_single':
        onPushTagSingle?.(tag);
        break;
      case 'delete_local':
        onDeleteTagLocal?.(tag);
        break;
      case 'delete_remote':
        onDeleteTagRemote?.(tag);
        break;
    }
  }
</script>

<div class="tags-panel" data-testid="tags-panel">
  {#if hasTagManagement}
    <div class="tags-toolbar" data-testid="tags-toolbar">
      <div class="tags-toolbar-actions">
        {#if onCreateTag !== undefined}
          <button
            type="button"
            class="tags-action-btn"
            data-testid="tags-create-btn"
            title={headKind === 'Unborn'
              ? '当前仓库尚无提交，无法创建标签'
              : writeDisabled
                ? (disabledReason ?? '当前不可创建标签')
                : '创建轻量或附注标签'}
            disabled={!canCreateTag}
            onclick={() => onCreateTag?.()}
          >
            + 新建标签
          </button>
        {/if}

        {#if onPushTagsAll !== undefined}
          <button
            type="button"
            class="tags-action-btn"
            data-testid="tags-push-all-btn"
            title={hasReadOnlyTags
              ? '存在非 UTF-8 不可写标签，请单推合法标签'
              : !hasRemotes
                ? '尚未配置远端'
                : writableTagCount === 0
                  ? '暂无可推送的本地标签'
                  : '推送全部本地标签到指定远端'}
            disabled={!canPushAllTags}
            onclick={() => onPushTagsAll?.()}
          >
            推送全部
          </button>
        {/if}

        {#if onToggleVerifySignatures !== undefined && hasRichTags}
          <button
            type="button"
            class={[
              'tags-action-btn',
              verifySignatures && 'tags-action-btn-active',
            ]}
            data-testid="tags-verify-signatures-btn"
            aria-pressed={verifySignatures}
            title="切换是否对附注标签执行本地只读 GPG/SSH 签名核验"
            disabled={tagsLoading}
            onclick={() => onToggleVerifySignatures?.(!verifySignatures)}
          >
            {verifySignatures ? '已验签' : '验签'}
          </button>
        {/if}
      </div>
    </div>

    {#if tagsError}
      <div class="tags-error-banner" role="alert" data-testid="tags-error-banner">
        <span>{tagsError}</span>
        {#if onRefreshTags !== undefined}
          <button
            type="button"
            class="tags-inline-link"
            data-testid="tags-error-retry-btn"
            onclick={() => onRefreshTags?.()}
          >
            重试
          </button>
        {/if}
      </div>
    {/if}
  {/if}

  {#if hasRichTags}
    {#if tagsLoading && effectiveTags.length === 0}
      <p class="tags-empty-text" data-testid="tags-loading-text">
        正在加载本地标签…
      </p>
    {:else if effectiveTags.length === 0}
      <p class="tags-empty-text" data-testid="tags-empty-state">
        暂无标签（No tags）
      </p>
    {:else}
      <ul class="tags-list" role="list" data-testid="tags-list">
        {#each effectiveTags as tag (tag.fullName)}
          <TagItemCard
            {tag}
            selected={isTagSelected(tag)}
            onClick={handleTagClick}
            onDoubleClick={handleTagDoubleClick}
            onOpenMenu={openContextMenuForTag}
          />
        {/each}
      </ul>
    {/if}
  {:else}
    {#key refTree?.repoId ?? '__no_repo__'}
      <Branches
        snapshot={refTree ?? null}
        branches={refTree !== null && refTree !== undefined ? undefined : fallbackTagEntries}
        mode="tags"
        {headKind}
        {headOid}
        {headBranch}
        {selectedRef}
        showSectionHeader={false}
        showStatusMeta={false}
        {isBusy}
        {disabled}
        emptyText="No tags"
        treeTestIdPrefix="tags-tree"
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
  {/if}

  {#if contextMenu !== null}
    <TagContextMenu
      tag={contextMenu.tag}
      items={contextMenuItems}
      menuStyle={contextMenuStyle}
      onMenuElementMount={(el) => {
        menuElement = el;
      }}
      onSelectAction={dispatchTagAction}
    />
  {/if}
</div>

<style>
  .tags-panel {
    position: relative;
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
    min-width: 0;
  }

  .tags-toolbar {
    display: flex;
    align-items: center;
    justify-content: flex-start;
    padding: 0 var(--sidebar-row-pad-end) var(--space-half) var(--space-1);
    min-width: 0;
  }

  .tags-toolbar-actions {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-1);
    min-width: 0;
  }

  .tags-action-btn {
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

  .tags-action-btn:hover:not(:disabled) {
    background: var(--bg-surface-hover);
    border-color: var(--border-strong);
  }

  .tags-action-btn-active {
    background: var(--bg-selected);
    border-color: var(--accent-primary);
    color: var(--accent-primary);
    font-weight: 600;
  }

  .tags-action-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .tags-action-btn:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }

  .tags-error-banner {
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

  .tags-inline-link {
    border: none;
    background: transparent;
    color: inherit;
    text-decoration: underline;
    font-size: var(--font-size-xs);
    cursor: pointer;
    flex-shrink: 0;
  }

  .tags-empty-text {
    margin: 0;
    padding: var(--space-half) var(--space-2);
    color: var(--text-muted);
    font-size: var(--font-size-xs);
  }

  .tags-list {
    list-style: none;
    margin: 0;
    padding: 0;
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
  }
</style>
