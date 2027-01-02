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
  import type { NonFastForwardRefreshStatus } from '../../app/repo-operation-state.svelte';
  import Branch from './Branch.svelte';
  import type {
    BranchCheckoutTriggerPayload,
    BranchCreateTriggerPayload,
    BranchStartPointKind,
  } from './Branch.types';
  import Push from './Push.svelte';
  import type { PushTriggerPayload, PushUpstreamStatus } from './Push.types';
  import type { PushLocalFeedbackState } from './Push.viewState';
  import Sync from './Sync.svelte';
  import type {
    SyncFeedbackDismissContext,
    SyncFetchTriggerPayload,
    SyncLocalFeedbackState,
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
    undoButton?: {
      readonly state: 'loading' | 'error' | 'empty' | 'ready';
      readonly enabled: boolean;
      readonly retryableError: boolean;
      readonly title: string;
      readonly depth: number;
      readonly summary: string | null;
      readonly inFlight: boolean;
      readonly shortcutLabel: string | null;
    } | null;
    onRetryUndoState?: () => void | Promise<void>;
    snapshot: RepoSnapshot | null;
    refs: RefTreeSnapshot | null;
    upstreamStatus?: SyncUpstreamStatus & PushUpstreamStatus;
    syncState: SyncProgressState | null;
    pullStrategy?: PullStrategy;
    rejectedNonFastForward: boolean;
    nonFastForwardDetail: string | null;
    nonFastForwardRefreshFailed?: boolean;
    nonFastForwardRefreshError?: string | null;
    nonFastForwardRefreshStatus?: NonFastForwardRefreshStatus;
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
    onOpenForcePushDialog?: () => void;
    canForcePushWithLease?: boolean;
    forcePushDisabledReason?: string | null;
    onCancelSync?: (operationId: string | null) => void | boolean | Promise<void | boolean>;
    onDismissSyncError?: (context?: SyncFeedbackDismissContext) => void;
    onRequestPullAfterNff?: () => void | Promise<void>;
    onCheckoutBranch?: (
      payload: BranchCheckoutTriggerPayload,
    ) => void | BranchOperationResponse | null | Promise<void | BranchOperationResponse | null>;
    onCreateBranch?: (
      payload: BranchCreateTriggerPayload,
    ) => void | BranchOperationResponse | null | Promise<void | BranchOperationResponse | null>;
    onBranchCreateDialogOpenChange?: (open: boolean, expectedToken?: number) => void;
    onSyncLocalFeedbackChange?: (state: SyncLocalFeedbackState) => void;
    onPushLocalFeedbackChange?: (state: PushLocalFeedbackState) => void;
  }

  let {
    useM11cControls,
    buttonDescriptors,
    leadingButtonDescriptors,
    trailingButtonDescriptors,
    undoButton = null,
    onRetryUndoState = undefined,
    snapshot,
    refs,
    upstreamStatus = undefined,
    syncState,
    pullStrategy = undefined,
    rejectedNonFastForward,
    nonFastForwardDetail,
    nonFastForwardRefreshFailed = false,
    nonFastForwardRefreshError = null,
    nonFastForwardRefreshStatus = undefined,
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
    onOpenForcePushDialog = undefined,
    canForcePushWithLease = undefined,
    forcePushDisabledReason = null,
    onCancelSync = undefined,
    onDismissSyncError = undefined,
    onRequestPullAfterNff = undefined,
    onCheckoutBranch = undefined,
    onCreateBranch = undefined,
    onBranchCreateDialogOpenChange = undefined,
    onSyncLocalFeedbackChange = undefined,
    onPushLocalFeedbackChange = undefined,
  }: ToolbarActionGroupProps = $props();

  const isolateToolbarSiblings = $derived<boolean>(
    branchCreateDialogOpen === true,
  );
</script>

<div class="toolbar-action-group" role="toolbar" aria-label="仓库操作工具栏">
  {#if useM11cControls}
    <div
      class="toolbar-btn-cluster"
      role="group"
      aria-label="仓库与刷新操作"
      inert={isolateToolbarSiblings ? true : undefined}
      aria-hidden={isolateToolbarSiblings ? 'true' : undefined}
    >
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
          aria-label={btn.title}
          title={btn.title}
          onclick={() => onButtonClick(btn.actionId)}
        >
          {#if btn.actionId === TOOLBAR_ACTION_IDS.OPEN_REPO}
            <svg class="toolbar-btn-icon" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
              <path d="M2.5 4.25A1.25 1.25 0 0 1 3.75 3h2.6l1.3 1.5h4.6a1.25 1.25 0 0 1 1.25 1.25v6a1.25 1.25 0 0 1-1.25 1.25h-8.5A1.25 1.25 0 0 1 2.5 11.75v-7.5Z" />
            </svg>
          {:else if btn.actionId === TOOLBAR_ACTION_IDS.REFRESH}
            <svg class="toolbar-btn-icon" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
              <path d="M13 8a5 5 0 1 1-1.28-3.35" />
              <path d="M13 2.75v2.75h-2.75" />
            </svg>
          {/if}
          <span class="toolbar-btn-label toolbar-btn-label-collapsible">{btn.label}</span>
          {#if btn.inFlight}
            <span class="btn-busy-dot" aria-hidden="true">…</span>
          {/if}
        </button>
      {/each}

      {#if undoButton !== null}
        <button
          type="button"
          class={[
            'toolbar-btn',
            undoButton.state === 'error' && 'toolbar-btn-undo-error',
          ]}
          data-testid="toolbar-btn-undo"
          data-action-id={TOOLBAR_ACTION_IDS.UNDO}
          data-can-undo={undoButton.enabled ? 'true' : 'false'}
          data-undo-state={undoButton.state}
          data-undo-depth={undoButton.depth}
          disabled={!undoButton.enabled && !undoButton.retryableError}
          aria-disabled={!undoButton.enabled && !undoButton.retryableError
            ? 'true'
            : undefined}
          aria-busy={undoButton.inFlight || undoButton.state === 'loading'
            ? 'true'
            : undefined}
          aria-label={undoButton.title}
          title={undoButton.title}
          onclick={() => {
            if (undoButton.retryableError) {
              void onRetryUndoState?.();
              return;
            }
            onButtonClick(TOOLBAR_ACTION_IDS.UNDO);
          }}
        >
          <svg
            class="toolbar-btn-icon"
            viewBox="0 0 16 16"
            fill="none"
            stroke="currentColor"
            stroke-width="1.5"
            stroke-linecap="round"
            stroke-linejoin="round"
            aria-hidden="true"
          >
            <path d="M5.25 4.25 2.5 7l2.75 2.75" />
            <path d="M3 7h6.25a4 4 0 1 1 0 8H7" />
          </svg>
          <span class="toolbar-btn-label toolbar-btn-label-collapsible">
            {undoButton.state === 'error' ? '重试撤销' : '撤销'}
          </span>
          {#if undoButton.inFlight || undoButton.state === 'loading'}
            <span class="btn-busy-dot" aria-hidden="true">…</span>
          {/if}
        </button>
      {/if}
    </div>

    {#key `${snapshot?.repoId ?? '__no_repo__'}:${selectionGeneration}`}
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
          hideTriggerDelta={true}
          {onCheckoutBranch}
          {onCreateBranch}
          onCreateDialogOpenChange={onBranchCreateDialogOpenChange}
        />

        <span class="toolbar-sub-divider" aria-hidden="true"></span>

        <div
          class="toolbar-sync-push-cluster"
          inert={isolateToolbarSiblings ? true : undefined}
          aria-hidden={isolateToolbarSiblings ? 'true' : undefined}
        >
          <Sync
            {snapshot}
            {selectionGeneration}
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
            inlineFeedback={false}
            onLocalFeedbackChange={onSyncLocalFeedbackChange}
            trackingSummaryMode="compact"
            {platform}
            onFetch={onSyncFetch}
            onPull={onSyncPull}
            {onPullStrategyChange}
            onCancel={onCancelSync}
            onDismissError={onDismissSyncError}
          />

          <Push
            {snapshot}
            {selectionGeneration}
            {refs}
            {upstreamStatus}
            pushState={syncState}
            {rejectedNonFastForward}
            {nonFastForwardDetail}
            {nonFastForwardRefreshFailed}
            {nonFastForwardRefreshError}
            {nonFastForwardRefreshStatus}
            {actions}
            focusScope={runtimeContext.focusScope}
            isTextInputFocused={runtimeContext.isTextInputFocused}
            {deliveredWaves}
            {deliveredActionIds}
            {isBusy}
            canPush={pushCanOverrideForChild}
            inlineFeedback={false}
            onLocalFeedbackChange={onPushLocalFeedbackChange}
            {platform}
            onPush={onSyncPush}
            {onOpenForcePushDialog}
            {canForcePushWithLease}
            {forcePushDisabledReason}
            onCancel={onCancelSync}
            onRequestPull={onRequestPullAfterNff}
            onDismissError={onDismissSyncError}
          />
        </div>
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
        aria-label={btn.title}
        title={btn.title}
        inert={isolateToolbarSiblings ? true : undefined}
        aria-hidden={isolateToolbarSiblings ? 'true' : undefined}
        onclick={() => onButtonClick(btn.actionId)}
      >
        <span class="toolbar-btn-label">{btn.label}</span>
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
        aria-label={btn.title}
        title={btn.title}
        inert={isolateToolbarSiblings ? true : undefined}
        aria-hidden={isolateToolbarSiblings ? 'true' : undefined}
        onclick={() => onButtonClick(btn.actionId)}
      >
        <span class="toolbar-btn-label">{btn.label}</span>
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
    flex-wrap: var(--toolbar-wrap);
    gap: var(--toolbar-group-gap);
    min-width: min-content;
    max-width: 100%;
    margin-left: auto;
    flex-shrink: 1;
  }

  @media (max-width: 960px) {
    .toolbar-action-group {
      margin-left: 0;
    }
  }

  .toolbar-btn-cluster {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1);
    flex-shrink: 0;
  }

  .toolbar-sub-divider {
    display: var(--toolbar-divider-display);
    width: var(--space-hairline);
    height: var(--toolbar-sub-divider-height);
    background: var(--border-subtle);
    flex-shrink: 0;
  }

  .toolbar-m11c-controls {
    display: inline-flex;
    align-items: center;
    flex: 0 1 auto;
    flex-wrap: var(--toolbar-wrap);
    gap: var(--toolbar-group-gap);
    min-width: min-content;
    max-width: 100%;
  }

  .toolbar-sync-push-cluster {
    display: inline-flex;
    align-items: center;
    flex: 0 0 auto;
    gap: var(--toolbar-group-gap);
    min-width: max-content;
  }

  .toolbar-btn {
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

  .toolbar-btn-undo-error {
    border-color: var(--branch-notice-error-border);
    color: var(--branch-notice-error-text);
  }

  .toolbar-btn-icon {
    width: var(--toolbar-icon-size);
    height: var(--toolbar-icon-size);
    flex-shrink: 0;
    color: var(--text-secondary);
  }

  .toolbar-btn-label {
    white-space: nowrap;
  }

  /* 1280px 常规宽窗下将带清晰图标的次高频按钮（Open Repo / Refresh）收敛为紧凑图标态，保障主工具栏单行不折行 */
  @media (max-width: 1320px) {
    .toolbar-btn-label-collapsible {
      display: none;
    }
  }

  .btn-busy-dot {
    font-family: var(--font-mono);
  }
</style>
