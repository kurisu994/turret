<script lang="ts">
  // 工具栏中间动作组：渲染基础按钮及 11C 模式下按 repoId 键控隔离的 Branch / Sync / Push 组合控件
  import type { ActionRuntimeContext } from '$lib/actions';
  import type { RepoSnapshot } from '$lib/ipc';
  import type {
    BranchOperationResponse,
    PullStrategy,
    RefTreeSnapshot,
    SyncOperationResponse,
  } from '$lib/ipc_m11';
  import type { ActionsStore } from '$stores/actions.svelte';
  import type { DeliveredWavesOption, KeyboardPlatform } from '$stores/focus.svelte';
  import Branch from './Branch.svelte';
  import type {
    BranchCheckoutTriggerPayload,
    BranchCreateTriggerPayload,
    BranchStartPointKind,
  } from './Branch.types';
  import Push from './Push.svelte';
  import type { PushTriggerPayload, PushUpstreamStatus } from './Push.types';
  import Sync from './Sync.svelte';
  import type {
    SyncFetchTriggerPayload,
    SyncProgressState,
    SyncPullTriggerPayload,
    SyncUpstreamStatus,
  } from './Sync.types';
  import {
    TOOLBAR_ACTION_IDS,
    type ToolbarButtonDescriptor,
  } from './Toolbar.types';

  interface ToolbarActionGroupProps {
    useM11cControls: boolean;
    buttonDescriptors: readonly ToolbarButtonDescriptor[];
    leadingButtonDescriptors: readonly ToolbarButtonDescriptor[];
    trailingButtonDescriptors: readonly ToolbarButtonDescriptor[];
    snapshot: RepoSnapshot | null;
    refs: RefTreeSnapshot | null;
    upstreamStatus?: SyncUpstreamStatus & PushUpstreamStatus;
    syncState: SyncProgressState | null;
    pullStrategy?: PullStrategy;
    rejectedNonFastForward: boolean;
    nonFastForwardDetail: string | null;
    actions: ActionsStore;
    runtimeContext: ActionRuntimeContext;
    deliveredWaves?: DeliveredWavesOption;
    deliveredActionIds?: ReadonlySet<string> | readonly string[];
    isBusy: boolean;
    branchCreateDialogOpen?: boolean;
    branchCreateOpenToken?: number;
    selectionGeneration?: number;
    branchDefaultStartPoint: string | null;
    branchDefaultStartPointKind?: BranchStartPointKind;
    branchDefaultName?: string | null;
    branchDefaultTrackUpstream?: boolean;
    branchDefaultUpstreamLabel?: string | null;
    canFetch?: boolean;
    canPull?: boolean;
    pushCanOverrideForChild?: boolean;
    platform: KeyboardPlatform;
    onButtonClick: (actionId: string) => void;
    onSyncFetch: (
      payload: SyncFetchTriggerPayload,
    ) => Promise<SyncOperationResponse | null | void>;
    onSyncPull: (
      payload: SyncPullTriggerPayload,
    ) => Promise<SyncOperationResponse | null | void>;
    onPullStrategyChange?: (strategy: PullStrategy) => void;
    onSyncPush: (
      payload: PushTriggerPayload,
    ) => Promise<SyncOperationResponse | null | void>;
    onCancelSync?: (operationId: string | null) => void | boolean | Promise<void | boolean>;
    onDismissSyncError?: () => void;
    onRequestPullAfterNff?: () => void | Promise<void>;
    onCheckoutBranch?: (
      payload: BranchCheckoutTriggerPayload,
    ) => void | BranchOperationResponse | null | Promise<void | BranchOperationResponse | null>;
    onCreateBranch?: (
      payload: BranchCreateTriggerPayload,
    ) => void | BranchOperationResponse | null | Promise<void | BranchOperationResponse | null>;
    onBranchCreateDialogOpenChange?: (open: boolean, expectedToken?: number) => void;
  }

  let {
    useM11cControls,
    buttonDescriptors,
    leadingButtonDescriptors,
    trailingButtonDescriptors,
    snapshot,
    refs,
    upstreamStatus = undefined,
    syncState,
    pullStrategy = undefined,
    rejectedNonFastForward,
    nonFastForwardDetail,
    actions,
    runtimeContext,
    deliveredWaves = undefined,
    deliveredActionIds = undefined,
    isBusy,
    branchCreateDialogOpen = undefined,
    branchCreateOpenToken = 0,
    selectionGeneration = 0,
    branchDefaultStartPoint,
    branchDefaultStartPointKind = 'auto',
    branchDefaultName = null,
    branchDefaultTrackUpstream = false,
    branchDefaultUpstreamLabel = null,
    canFetch = undefined,
    canPull = undefined,
    pushCanOverrideForChild = undefined,
    platform,
    onButtonClick,
    onSyncFetch,
    onSyncPull,
    onPullStrategyChange = undefined,
    onSyncPush,
    onCancelSync = undefined,
    onDismissSyncError = undefined,
    onRequestPullAfterNff = undefined,
    onCheckoutBranch = undefined,
    onCreateBranch = undefined,
    onBranchCreateDialogOpenChange = undefined,
  }: ToolbarActionGroupProps = $props();
</script>

<div class="toolbar-action-group" role="toolbar" aria-label="仓库操作工具栏">
  {#if useM11cControls}
    {#each leadingButtonDescriptors as btn (btn.actionId)}
      <button
        type="button"
        class={[
          'toolbar-btn',
          btn.actionId === TOOLBAR_ACTION_IDS.OPEN_REPO && 'toolbar-btn-primary',
        ]}
        data-testid={btn.testId}
        data-action-id={btn.actionId}
        data-disabled-reason={btn.disabledReason ?? ''}
        disabled={!btn.enabled}
        aria-disabled={!btn.enabled ? 'true' : undefined}
        aria-busy={btn.inFlight ? 'true' : undefined}
        title={btn.title}
        onclick={() => onButtonClick(btn.actionId)}
      >
        <span>{btn.label}</span>
        {#if btn.inFlight}
          <span class="btn-busy-dot" aria-hidden="true">…</span>
        {/if}
      </button>
    {/each}

    {#key snapshot?.repoId ?? '__no_repo__'}
      <div class="toolbar-m11c-controls" data-testid="toolbar-m11c-controls">
        <Branch
          {snapshot}
          {refs}
          {actions}
          focusScope={runtimeContext.focusScope}
          isTextInputFocused={runtimeContext.isTextInputFocused}
          {deliveredWaves}
          {deliveredActionIds}
          {isBusy}
          createDialogOpen={branchCreateDialogOpen}
          createDialogOpenToken={branchCreateOpenToken}
          {selectionGeneration}
          defaultStartPoint={branchDefaultStartPoint}
          defaultStartPointKind={branchDefaultStartPointKind}
          defaultBranchName={branchDefaultName}
          defaultTrackUpstream={branchDefaultTrackUpstream}
          defaultUpstreamLabel={branchDefaultUpstreamLabel}
          {platform}
          {onCheckoutBranch}
          {onCreateBranch}
          onCreateDialogOpenChange={onBranchCreateDialogOpenChange}
        />

        <Sync
          {snapshot}
          {refs}
          {upstreamStatus}
          {syncState}
          {pullStrategy}
          {actions}
          focusScope={runtimeContext.focusScope}
          isTextInputFocused={runtimeContext.isTextInputFocused}
          {deliveredWaves}
          {deliveredActionIds}
          {isBusy}
          {canFetch}
          {canPull}
          {platform}
          onFetch={onSyncFetch}
          onPull={onSyncPull}
          {onPullStrategyChange}
          onCancel={onCancelSync}
          onDismissError={onDismissSyncError}
        />

        <Push
          {snapshot}
          {refs}
          {upstreamStatus}
          pushState={syncState}
          {rejectedNonFastForward}
          {nonFastForwardDetail}
          {actions}
          focusScope={runtimeContext.focusScope}
          isTextInputFocused={runtimeContext.isTextInputFocused}
          {deliveredWaves}
          {deliveredActionIds}
          {isBusy}
          canPush={pushCanOverrideForChild}
          {platform}
          onPush={onSyncPush}
          onCancel={onCancelSync}
          onRequestPull={onRequestPullAfterNff}
          onDismissError={onDismissSyncError}
        />
      </div>
    {/key}

    {#each trailingButtonDescriptors as btn (btn.actionId)}
      <button
        type="button"
        class="toolbar-btn"
        data-testid={btn.testId}
        data-action-id={btn.actionId}
        data-disabled-reason={btn.disabledReason ?? ''}
        disabled={!btn.enabled}
        aria-disabled={!btn.enabled ? 'true' : undefined}
        aria-busy={btn.inFlight ? 'true' : undefined}
        title={btn.title}
        onclick={() => onButtonClick(btn.actionId)}
      >
        <span>{btn.label}</span>
        {#if btn.inFlight}
          <span class="btn-busy-dot" aria-hidden="true">…</span>
        {/if}
      </button>
    {/each}
  {:else}
    {#each buttonDescriptors as btn (btn.actionId)}
      <button
        type="button"
        class={[
          'toolbar-btn',
          btn.actionId === TOOLBAR_ACTION_IDS.OPEN_REPO && 'toolbar-btn-primary',
        ]}
        data-testid={btn.testId}
        data-action-id={btn.actionId}
        data-disabled-reason={btn.disabledReason ?? ''}
        disabled={!btn.enabled}
        aria-disabled={!btn.enabled ? 'true' : undefined}
        aria-busy={btn.inFlight ? 'true' : undefined}
        title={btn.title}
        onclick={() => onButtonClick(btn.actionId)}
      >
        <span>{btn.label}</span>
        {#if btn.inFlight}
          <span class="btn-busy-dot" aria-hidden="true">…</span>
        {/if}
      </button>
    {/each}
  {/if}
</div>

<style>
  .toolbar-action-group {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: var(--space-1);
    flex-shrink: 0;
  }

  .toolbar-m11c-controls {
    display: inline-flex;
    align-items: center;
    flex-wrap: wrap;
    gap: var(--space-2);
    min-width: 0;
  }

  .toolbar-btn {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1);
    padding: var(--space-1) var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    font-weight: 500;
    cursor: pointer;
    white-space: nowrap;
  }

  .toolbar-btn:hover:not(:disabled) {
    background: var(--bg-surface-hover);
    border-color: var(--border-strong);
  }

  .toolbar-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .toolbar-btn:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }

  .toolbar-btn-primary {
    border-color: var(--accent-primary);
  }

  .btn-busy-dot {
    font-family: var(--font-mono);
  }
</style>
