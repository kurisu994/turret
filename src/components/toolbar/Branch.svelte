<script module lang="ts">
  import type { ActionRuntimeContext } from '$lib/actions';
  import { normalizeCommandError, type CommandError } from '$lib/ipc';
  import { actionsStore, type ActionsStore } from '$stores/actions.svelte';
  import { detectKeyboardPlatform } from '$stores/focus.svelte';
  import { redactCommandError } from './Activity.redact';
  import {
    BRANCH_ACTION_IDS,
    BRANCH_DEFAULT_DELIVERED_WAVES,
    CUSTOM_START_POINT_SENTINEL,
    type BranchNameValidationErrorCode,
    type BranchNameValidationResult,
    type BranchStartPointKind,
    type BranchStartPointValidationResult,
    type BranchStartPointDraft,
    type BranchDropdownItem,
    type BranchCurrentSummary,
    type BranchCheckoutTriggerPayload,
    type BranchCreateTriggerPayload,
    type BranchActionCapability,
    type BranchFocusableTarget,
    type BranchProps,
  } from './Branch.types';
  import {
    validateBranchName,
    validateBranchStartPoint,
    resolveInitialStartPointDraft,
  } from './Branch.validation';
  import {
    isEventTargetInside,
    buildBranchDropdownItems,
    buildBranchCurrentSummary,
    captureBranchFocusTarget,
    evaluateBranchActionCapability,
  } from './Branch.helpers';
  export {
    BRANCH_ACTION_IDS, BRANCH_DEFAULT_DELIVERED_WAVES, CUSTOM_START_POINT_SENTINEL,
    validateBranchName, validateBranchStartPoint, resolveInitialStartPointDraft,
    buildBranchDropdownItems, buildBranchCurrentSummary, captureBranchFocusTarget,
    evaluateBranchActionCapability, type BranchNameValidationErrorCode, type BranchNameValidationResult,
    type BranchStartPointKind, type BranchStartPointValidationResult, type BranchStartPointDraft, type BranchDropdownItem,
    type BranchCurrentSummary, type BranchCheckoutTriggerPayload, type BranchCreateTriggerPayload,
    type BranchActionCapability, type BranchFocusableTarget, type BranchProps,
  };
</script>

<script lang="ts">
  // 工具栏分支控件入口：当前分支触发按钮、下拉切换本地分支与新建分支对话框编排
  import BranchCreateDialog from './BranchCreateDialog.svelte';
  import BranchDropdownMenu from './BranchDropdownMenu.svelte';
  import { formatCompactSyncDeltaCount } from './Sync.helpers';
  import { splitSlashedBranchDisplay } from './Toolbar.types';

  let {
    snapshot = null,
    refs = null,
    actions = undefined,
    focusScope = undefined,
    isTextInputFocused = undefined,
    syncActionEnablementWithStore = undefined,
    deliveredWaves = undefined,
    deliveredActionIds = undefined,
    isBusy = false,
    createDialogOpen = undefined,
    createDialogOpenToken = 0,
    selectionGeneration = 0,
    defaultStartPoint = null,
    defaultStartPointKind = 'auto',
    defaultBranchName = null,
    defaultTrackUpstream = false,
    defaultUpstreamLabel = null,
    platform = detectKeyboardPlatform(),
    hideTriggerDelta = false,
    onCheckoutBranch = undefined,
    onCreateBranch = undefined,
    onCreateDialogOpenChange = undefined,
  }: BranchProps = $props();

  const resolvedActions = $derived<ActionsStore>(actions ?? actionsStore);
  const shouldSyncWithActionsStore = $derived<boolean>(
    syncActionEnablementWithStore ??
      (actions !== undefined &&
        actions !== actionsStore &&
        deliveredWaves === undefined &&
        deliveredActionIds === undefined),
  );

  let dropdownOpen = $state<boolean>(false);
  let internalDialogOpen = $state<boolean>(false);
  let dialogOriginElement = $state<unknown>(null);
  let submittingCreate = $state<boolean>(false);
  let checkingOutBranch = $state<string | null>(null);
  let checkoutError = $state<CommandError | null>(null);

  let dropdownRootEl = $state<HTMLDivElement | null>(null);
  let triggerBtnEl = $state<HTMLButtonElement | null>(null);

  const isDialogOpen = $derived<boolean>(
    createDialogOpen !== undefined ? createDialogOpen : internalDialogOpen,
  );

  const localBranchItems = $derived<BranchDropdownItem[]>(
    buildBranchDropdownItems(snapshot, refs),
  );

  const localBranchNames = $derived<readonly string[]>(
    localBranchItems.map((item) => item.shortName),
  );

  const currentSummary = $derived<BranchCurrentSummary>(
    buildBranchCurrentSummary(snapshot, refs, localBranchItems),
  );

  /** 对常规带斜杠分支名按最后斜杠拆段，受限时优先压缩前缀并保留末段（如 /login、/browse）可见 */
  const slashedBranchSegments = $derived<{ prefix: string; leaf: string } | null>(
    currentSummary.headKind === 'Normal'
      ? splitSlashedBranchDisplay(currentSummary.displayLabel)
      : null,
  );

  const hasSyncDelta = $derived<boolean>(
    currentSummary.ahead > 0 || currentSummary.behind > 0,
  );
  const showTriggerDelta = $derived<boolean>(!hideTriggerDelta && hasSyncDelta);
  const aheadDisplayText = $derived<string>(
    formatCompactSyncDeltaCount(currentSummary.ahead),
  );
  const behindDisplayText = $derived<string>(
    formatCompactSyncDeltaCount(currentSummary.behind),
  );
  const deltaAccessibleSummary = $derived.by<string>(() => {
    const parts: string[] = [];
    if (currentSummary.ahead > 0) {
      parts.push(`领先 ${currentSummary.ahead} 个提交`);
    }
    if (currentSummary.behind > 0) {
      parts.push(`落后 ${currentSummary.behind} 个提交`);
    }
    return parts.join('，');
  });
  const triggerAriaLabel = $derived.by<string>(() => {
    if (!currentSummary.hasRepo) {
      return '切换或新建分支（请先打开本地仓库）';
    }
    const parts = [`切换或新建分支，当前分支：${currentSummary.displayLabel}`];
    if (currentSummary.dirty) {
      parts.push('有未提交改动');
    }
    if (deltaAccessibleSummary.length > 0) {
      parts.push(deltaAccessibleSummary);
    }
    return parts.join('，');
  });
  const triggerTitle = $derived.by<string>(() => {
    if (!currentSummary.hasRepo) {
      return '请先打开本地仓库';
    }
    const dirtySuffix = currentSummary.dirty ? '（工作区有未提交改动）' : '';
    const deltaSuffix =
      deltaAccessibleSummary.length > 0 ? `（${deltaAccessibleSummary}）` : '';
    return `当前分支：${currentSummary.displayLabel}${dirtySuffix}${deltaSuffix}（点击切换或新建分支）`;
  });

  const runtimeContext = $derived.by<ActionRuntimeContext>(() => {
    const snap = snapshot;
    const expectedHeadFull =
      snap !== null &&
      snap.headKind === 'Normal' &&
      snap.headBranch !== null &&
      snap.headBranch.trim().length > 0
        ? snap.headBranch.trim().startsWith('refs/heads/')
          ? snap.headBranch.trim()
          : `refs/heads/${snap.headBranch.trim()}`
        : null;
    const headEntry =
      refs !== null &&
      snap !== null &&
      refs.repoId === snap.repoId &&
      refs.stateVersion === snap.stateVersion &&
      expectedHeadFull !== null &&
      refs.headRef === expectedHeadFull
        ? refs.localBranches.find(
            (entry) =>
              entry.fullName === expectedHeadFull ||
              entry.shortName === snap.headBranch?.trim(),
          )
        : undefined;
    return {
      focusScope: focusScope ?? resolvedActions.activeFocusScope,
      isTextInputFocused:
        isTextInputFocused ?? resolvedActions.isTextInputFocused,
      hasRepo: snap !== null,
      hasSelection: false,
      hasStagedChanges: snap !== null && snap.allowedActions.hasStagedChanges,
      hasUnstagedChanges: snap !== null && snap.allowedActions.canStage,
      hasActiveOperation: snap !== null && snap.operationKind !== 'None',
      hasUpstream:
        headEntry !== undefined &&
        headEntry.upstreamFullName !== null &&
        headEntry.upstreamFullName.trim().length > 0,
      isBusy: isBusy || checkingOutBranch !== null || submittingCreate,
    };
  });

  const newBranchCapability = $derived<BranchActionCapability>(
    evaluateBranchActionCapability(BRANCH_ACTION_IDS.NEW, runtimeContext, {
      snapshot,
      actions: resolvedActions,
      syncWithStore: shouldSyncWithActionsStore,
      deliveredWaves,
      deliveredActionIds,
      platform,
    }),
  );

  // P2-04：基于显式起点（如远端跟踪分支）建分支不依赖当前 HEAD，单独评估能力以保持 Unborn 仓库入口与提交一致
  const explicitStartPointNewBranchCapability = $derived<BranchActionCapability>(
    evaluateBranchActionCapability(BRANCH_ACTION_IDS.NEW, runtimeContext, {
      snapshot,
      actions: resolvedActions,
      syncWithStore: shouldSyncWithActionsStore,
      deliveredWaves,
      deliveredActionIds,
      platform,
      allowExplicitStartPoint: true,
    }),
  );

  const checkoutCapability = $derived<BranchActionCapability>(
    evaluateBranchActionCapability(BRANCH_ACTION_IDS.CHECKOUT, runtimeContext, {
      snapshot,
      actions: resolvedActions,
      syncWithStore: shouldSyncWithActionsStore,
      deliveredWaves,
      deliveredActionIds,
      platform,
    }),
  );

  function closeDropdown(restoreFocus = false): void {
    if (!dropdownOpen) {
      return;
    }
    dropdownOpen = false;
    if (restoreFocus) {
      triggerBtnEl?.focus();
    }
  }

  function openCreateDialog(originElement: unknown = null): void {
    if (!newBranchCapability.enabled && createDialogOpen === undefined) {
      return;
    }
    dropdownOpen = false;
    checkoutError = null;
    dialogOriginElement = originElement;
    if (createDialogOpen === undefined) {
      internalDialogOpen = true;
    }
    onCreateDialogOpenChange?.(true);
  }

  function handleDialogRequestClose(expectedToken?: number): void {
    dialogOriginElement = null;
    if (createDialogOpen === undefined) {
      internalDialogOpen = false;
    }
    if (expectedToken !== undefined && expectedToken > 0) {
      onCreateDialogOpenChange?.(false, expectedToken);
    } else {
      onCreateDialogOpenChange?.(false);
    }
  }

  // 下拉列表展开期间监听 Escape 与外部点击关闭
  $effect(() => {
    if (!dropdownOpen || typeof window === 'undefined') {
      return undefined;
    }
    const handleKeyDown = (event: KeyboardEvent): void => {
      if (event.key === 'Escape') {
        event.preventDefault();
        event.stopPropagation();
        closeDropdown(true);
      }
    };
    const handlePointerDown = (event: Event): void => {
      if (!isEventTargetInside(dropdownRootEl, event.target)) {
        closeDropdown(false);
      }
    };
    window.addEventListener('keydown', handleKeyDown);
    window.addEventListener('pointerdown', handlePointerDown);
    window.addEventListener('click', handlePointerDown);
    return () => {
      window.removeEventListener('keydown', handleKeyDown);
      window.removeEventListener('pointerdown', handlePointerDown);
      window.removeEventListener('click', handlePointerDown);
    };
  });

  async function handleCheckoutItemClick(
    item: BranchDropdownItem,
  ): Promise<void> {
    if (item.isHead || !checkoutCapability.enabled || snapshot === null) {
      return;
    }
    checkoutError = null;
    checkingOutBranch = item.shortName;

    const fullRefName =
      item.fullName.trim().length > 0
        ? item.fullName.trim()
        : `refs/heads/${item.shortName}`;

    const payload: BranchCheckoutTriggerPayload = {
      repoId: snapshot.repoId,
      targetRef: item.shortName,
      fullRefName,
      intent: 'Checkout',
      expectedStateVersion: snapshot.stateVersion,
    };

    try {
      if (onCheckoutBranch !== undefined) {
        await onCheckoutBranch(payload);
      } else if (resolvedActions.hasHandler(BRANCH_ACTION_IDS.CHECKOUT)) {
        const res = await resolvedActions.dispatchAction(
          BRANCH_ACTION_IDS.CHECKOUT,
          runtimeContext,
        );
        if (!res.executed && res.error) {
          checkoutError = redactCommandError(res.error);
          return;
        }
      }
      closeDropdown(true);
    } catch (err) {
      checkoutError = redactCommandError(normalizeCommandError(err));
    } finally {
      checkingOutBranch = null;
    }
  }
</script>

<div
  class="toolbar-branch-root"
  data-testid="toolbar-branch-root"
  data-has-repo={currentSummary.hasRepo ? 'true' : 'false'}
  data-dirty={currentSummary.dirty ? 'true' : 'false'}
  data-dropdown-open={dropdownOpen ? 'true' : 'false'}
  inert={isDialogOpen ? true : undefined}
  aria-hidden={isDialogOpen ? 'true' : undefined}
  {@attach (node) => {
    dropdownRootEl = node;
    return () => {
      dropdownRootEl = null;
    };
  }}
>
  <button
    type="button"
    class={[
      'branch-trigger-btn',
      dropdownOpen && 'branch-trigger-btn-open',
      currentSummary.headKind === 'Detached' && 'branch-trigger-btn-detached',
      showTriggerDelta && 'branch-trigger-btn-with-delta',
    ]}
    data-testid="toolbar-branch-trigger"
    aria-haspopup="menu"
    aria-expanded={dropdownOpen}
    aria-label={triggerAriaLabel}
    disabled={!currentSummary.hasRepo}
    title={triggerTitle}
    {@attach (node) => {
      triggerBtnEl = node;
      return () => {
        triggerBtnEl = null;
      };
    }}
    onclick={() => {
      if (!currentSummary.hasRepo) {
        return;
      }
      checkoutError = null;
      dropdownOpen = !dropdownOpen;
    }}
  >
    <svg
      class="branch-trigger-icon"
      viewBox="0 0 16 16"
      fill="none"
      stroke="currentColor"
      stroke-width="1.5"
      stroke-linecap="round"
      stroke-linejoin="round"
      aria-hidden="true"
    >
      <circle cx="4.5" cy="3.75" r="1.5" />
      <circle cx="4.5" cy="12.25" r="1.5" />
      <circle cx="11.5" cy="6" r="1.5" />
      <path d="M4.5 5.25v5.5" />
      <path d="M11.5 7.5c0 2-1.2 2.75-3.5 2.75H4.5" />
    </svg>
    {#if slashedBranchSegments}
      <span
        class="branch-trigger-label branch-trigger-label-slashed"
        data-testid="toolbar-branch-current-label"
        data-slashed="true"
      ><span class="branch-segment-prefix">{slashedBranchSegments.prefix}</span><span class="branch-segment-leaf">{slashedBranchSegments.leaf}</span></span>
    {:else}
      <span
        class="branch-trigger-label"
        data-testid="toolbar-branch-current-label"
      >
        {currentSummary.displayLabel}
      </span>
    {/if}
    {#if currentSummary.dirty}
      <span
        class="branch-dirty-dot"
        data-testid="toolbar-branch-dirty-indicator"
        title="工作区存在未提交改动"
        aria-label="工作区存在未提交改动"
      >
        *
      </span>
    {/if}
    {#if showTriggerDelta}
      <span
        class="branch-trigger-delta"
        data-testid="toolbar-branch-ahead-behind"
        data-ahead-count={currentSummary.ahead}
        data-behind-count={currentSummary.behind}
        title={deltaAccessibleSummary}
        aria-label={deltaAccessibleSummary}
      >
        {#if currentSummary.ahead > 0}
          <span
            data-testid="toolbar-branch-ahead-count"
            title={`领先上游 ${currentSummary.ahead} 个提交`}
          >
            ↑{aheadDisplayText}
          </span>
        {/if}
        {#if currentSummary.behind > 0}
          <span
            data-testid="toolbar-branch-behind-count"
            title={`落后上游 ${currentSummary.behind} 个提交`}
          >
            ↓{behindDisplayText}
          </span>
        {/if}
      </span>
    {/if}
    <svg
      class="branch-trigger-caret"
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

  {#if dropdownOpen}
    <BranchDropdownMenu
      {localBranchItems}
      {currentSummary}
      {checkoutCapability}
      {newBranchCapability}
      {checkingOutBranch}
      {checkoutError}
      onSelectBranch={(item) => void handleCheckoutItemClick(item)}
      onOpenCreateDialog={() => openCreateDialog(triggerBtnEl)}
    />
  {/if}
</div>

<BranchCreateDialog
  open={isDialogOpen}
  openToken={createDialogOpenToken}
  {selectionGeneration}
  {snapshot}
  {localBranchItems}
  {localBranchNames}
  {currentSummary}
  {defaultStartPoint}
  {defaultStartPointKind}
  {defaultBranchName}
  {defaultTrackUpstream}
  {defaultUpstreamLabel}
  canCreate={newBranchCapability.enabled}
  canCreateFromExplicitStartPoint={explicitStartPointNewBranchCapability.enabled}
  {runtimeContext}
  {resolvedActions}
  originElement={dialogOriginElement}
  fallbackFocusEl={triggerBtnEl}
  {onCreateBranch}
  onRequestClose={handleDialogRequestClose}
  onSubmittingChange={(next) => {
    submittingCreate = next;
  }}
/>

<style>
  .toolbar-branch-root {
    position: relative;
    display: inline-flex;
    align-items: center;
    flex: 0 1 auto;
    min-width: 0;
    max-width: 100%;
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    line-height: var(--line-height-base);
    color: var(--text-primary);
  }

  .branch-trigger-btn {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1);
    height: var(--control-height);
    min-width: 0;
    max-width: min(var(--toolbar-branch-max-width), 100%);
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
    box-sizing: border-box;
    overflow: hidden;
    flex: 0 1 auto;
  }

  .branch-trigger-btn-with-delta {
    max-width: min(var(--toolbar-branch-with-delta-max-width), 100%);
  }

  .branch-trigger-btn:hover:not(:disabled) {
    background: var(--bg-surface-hover);
    border-color: var(--border-strong);
  }

  .branch-trigger-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .branch-trigger-btn:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }

  .branch-trigger-btn-open {
    background: var(--bg-selected);
    border-color: var(--accent-primary);
  }

  .branch-trigger-btn-detached {
    background: var(--bg-surface);
    color: var(--text-primary);
    border-color: var(--sidebar-detached-border);
  }

  .branch-trigger-btn-detached .branch-trigger-icon {
    color: var(--status-warning-text);
  }

  .branch-trigger-icon {
    width: var(--toolbar-icon-size);
    height: var(--toolbar-icon-size);
    flex-shrink: 0;
    color: var(--text-secondary);
  }

  /* 1280px 常规宽窗下收拢分支下拉按钮左侧装饰图标，保护真实冲突脏态 * 与分支名有效文字宽度（P2-04） */
  @media (max-width: 1320px) {
    .branch-trigger-icon {
      display: none;
    }
  }

  .branch-trigger-caret {
    width: var(--toolbar-badge-icon-size);
    height: var(--toolbar-badge-icon-size);
    flex-shrink: 0;
    color: var(--text-muted);
  }

  .branch-trigger-label {
    flex: 1 1 auto;
    min-width: var(--toolbar-branch-label-min-width);
    font-family: var(--font-mono);
    font-weight: 500;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .branch-trigger-label-slashed {
    display: inline-flex;
    align-items: baseline;
    text-overflow: clip;
  }

  .branch-segment-prefix {
    flex: 0 1 auto;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .branch-segment-leaf {
    flex: 0 0 auto;
    min-width: 0;
    max-width: 100%;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .branch-dirty-dot {
    color: var(--status-warning-text);
    font-family: var(--font-mono);
    font-weight: 700;
    font-size: var(--font-size-xs);
    flex-shrink: 0;
  }

  .branch-trigger-delta {
    display: inline-flex;
    align-items: center;
    gap: var(--space-half);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    color: var(--text-secondary);
    flex-shrink: 0;
  }
</style>
