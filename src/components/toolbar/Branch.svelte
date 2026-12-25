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
    type BranchStartPointValidationResult, type BranchStartPointDraft, type BranchDropdownItem,
    type BranchCurrentSummary, type BranchCheckoutTriggerPayload, type BranchCreateTriggerPayload,
    type BranchActionCapability, type BranchFocusableTarget, type BranchProps,
  };
</script>

<script lang="ts">
  // 工具栏分支下拉与新建分支对话框实现
  import { untrack } from 'svelte';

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
    defaultStartPoint = null,
    platform = detectKeyboardPlatform(),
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
  let branchNameInput = $state<string>('');
  let branchNameTouched = $state<boolean>(false);
  let startPointSelect = $state<string>('');
  let customStartPoint = $state<string>('');
  let checkoutAfterCreate = $state<boolean>(true);
  let submittingCreate = $state<boolean>(false);
  let checkingOutBranch = $state<string | null>(null);
  let submitError = $state<CommandError | null>(null);
  let checkoutError = $state<CommandError | null>(null);

  let dropdownRootEl = $state<HTMLDivElement | null>(null);
  let triggerBtnEl = $state<HTMLButtonElement | null>(null);
  let nameInputEl = $state<HTMLInputElement | null>(null);

  let previousDialogFocus: BranchFocusableTarget | null = null;
  let wasDialogOpen = false;
  let focusRestoredForClose = false;
  let draftInitializedForOpen = false;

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

  const nameValidation = $derived<BranchNameValidationResult>(
    validateBranchName(branchNameInput, localBranchNames),
  );

  const effectiveRawStartPoint = $derived<string | null>(
    startPointSelect === CUSTOM_START_POINT_SENTINEL
      ? customStartPoint
      : startPointSelect.length > 0
        ? startPointSelect
        : null,
  );

  const startPointValidation = $derived<BranchStartPointValidationResult>(
    validateBranchStartPoint(effectiveRawStartPoint),
  );

  const showNameError = $derived<boolean>(
    !nameValidation.valid &&
      (branchNameTouched || branchNameInput.length > 0),
  );

  const canSubmitCreate = $derived<boolean>(
    snapshot !== null &&
      !submittingCreate &&
      newBranchCapability.enabled &&
      nameValidation.valid &&
      startPointValidation.valid,
  );

  function initializeDialogDraft(prefillStartPoint: string | null): void {
    branchNameInput = '';
    branchNameTouched = false;
    checkoutAfterCreate = true;
    submitError = null;
    const initialDraft = resolveInitialStartPointDraft(
      prefillStartPoint,
      localBranchItems,
    );
    startPointSelect = initialDraft.startPointSelect;
    customStartPoint = initialDraft.customStartPoint;
  }

  function restoreDialogFocusOnce(): void {
    if (focusRestoredForClose) {
      return;
    }
    focusRestoredForClose = true;
    const captured = previousDialogFocus;
    previousDialogFocus = null;
    if (captured !== null && captured.isAlive()) {
      captured.focus();
      return;
    }
    triggerBtnEl?.focus();
  }

  function openCreateDialog(
    originElement: unknown = null,
    prefillStartPoint: string | null = defaultStartPoint,
  ): void {
    if (!newBranchCapability.enabled && createDialogOpen === undefined) {
      return;
    }
    dropdownOpen = false;
    checkoutError = null;
    focusRestoredForClose = false;
    if (previousDialogFocus === null) {
      const fallbackActive =
        originElement ??
        (typeof document !== 'undefined' ? document.activeElement : null);
      previousDialogFocus = captureBranchFocusTarget(fallbackActive);
    }
    initializeDialogDraft(prefillStartPoint);
    draftInitializedForOpen = true;
    if (createDialogOpen === undefined) {
      internalDialogOpen = true;
    }
    onCreateDialogOpenChange?.(true);
  }

  function closeCreateDialog(restoreFocus = true): void {
    submittingCreate = false;
    submitError = null;
    draftInitializedForOpen = false;
    if (createDialogOpen === undefined) {
      internalDialogOpen = false;
    }
    onCreateDialogOpenChange?.(false);
    if (restoreFocus) {
      restoreDialogFocusOnce();
    } else {
      focusRestoredForClose = true;
      previousDialogFocus = null;
    }
  }

  function closeDropdown(restoreFocus = false): void {
    if (!dropdownOpen) {
      return;
    }
    dropdownOpen = false;
    if (restoreFocus) {
      triggerBtnEl?.focus();
    }
  }

  // 监测对话框开关转换（支持外部受控 createDialogOpen 切换）：打开时捕获原焦点并重置草稿，关闭时幂等恢复焦点
  $effect(() => {
    const openNow = isDialogOpen;
    if (openNow && !wasDialogOpen) {
      wasDialogOpen = true;
      untrack(() => {
        focusRestoredForClose = false;
        if (previousDialogFocus === null && typeof document !== 'undefined') {
          previousDialogFocus = captureBranchFocusTarget(document.activeElement);
        }
        if (!draftInitializedForOpen) {
          initializeDialogDraft(defaultStartPoint);
          draftInitializedForOpen = true;
        }
      });
    } else if (!openNow && wasDialogOpen) {
      wasDialogOpen = false;
      untrack(() => {
        submittingCreate = false;
        submitError = null;
        draftInitializedForOpen = false;
        restoreDialogFocusOnce();
      });
    }
  });

  // 对话框打开且输入框挂载完成后自动聚焦分支名称输入框
  $effect(() => {
    const el = nameInputEl;
    if (isDialogOpen && el !== null) {
      untrack(() => {
        el.focus();
      });
    }
  });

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

  // 对话框打开期间兜底监听 Escape 取消关闭
  $effect(() => {
    if (!isDialogOpen || typeof window === 'undefined') {
      return undefined;
    }
    const handleDialogEscape = (event: KeyboardEvent): void => {
      if (event.defaultPrevented) {
        return;
      }
      if (event.key === 'Escape') {
        event.preventDefault();
        event.stopPropagation();
        closeCreateDialog(true);
      }
    };
    window.addEventListener('keydown', handleDialogEscape);
    return () => {
      window.removeEventListener('keydown', handleDialogEscape);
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

  async function handleCreateSubmit(): Promise<void> {
    branchNameTouched = true;
    if (!nameValidation.valid || !startPointValidation.valid) {
      return;
    }
    if (snapshot === null || submittingCreate || !newBranchCapability.enabled) {
      return;
    }

    submittingCreate = true;
    submitError = null;

    const payload: BranchCreateTriggerPayload = {
      repoId: snapshot.repoId,
      name: branchNameInput,
      startPoint: startPointValidation.normalized,
      checkoutAfterCreate,
      expectedStateVersion: snapshot.stateVersion,
    };

    try {
      if (onCreateBranch !== undefined) {
        await onCreateBranch(payload);
      } else if (resolvedActions.hasHandler(BRANCH_ACTION_IDS.NEW)) {
        const res = await resolvedActions.dispatchAction(
          BRANCH_ACTION_IDS.NEW,
          runtimeContext,
        );
        if (!res.executed && res.error) {
          submitError = redactCommandError(res.error);
          return;
        }
      }
      closeCreateDialog(true);
    } catch (err) {
      submitError = redactCommandError(normalizeCommandError(err));
    } finally {
      submittingCreate = false;
    }
  }

  function handleFormSubmit(event: SubmitEvent): void {
    event.preventDefault();
    void handleCreateSubmit();
  }

  function handleDialogFieldKeyDown(event: KeyboardEvent): void {
    if (event.key === 'Escape') {
      event.preventDefault();
      event.stopPropagation();
      closeCreateDialog(true);
      return;
    }
    if (event.key === 'Enter') {
      event.preventDefault();
      void handleCreateSubmit();
    }
  }
</script>

<div
  class="toolbar-branch-root"
  data-testid="toolbar-branch-root"
  data-has-repo={currentSummary.hasRepo ? 'true' : 'false'}
  data-dirty={currentSummary.dirty ? 'true' : 'false'}
  data-dropdown-open={dropdownOpen ? 'true' : 'false'}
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
    ]}
    data-testid="toolbar-branch-trigger"
    aria-haspopup="menu"
    aria-expanded={dropdownOpen}
    disabled={!currentSummary.hasRepo}
    title={currentSummary.hasRepo
      ? `当前分支：${currentSummary.displayLabel}${currentSummary.dirty ? '（工作区有未提交改动）' : ''}`
      : '请先打开本地仓库'}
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
    <span class="branch-trigger-prefix" aria-hidden="true">⎇</span>
    <span
      class="branch-trigger-label"
      data-testid="toolbar-branch-current-label"
    >
      {currentSummary.displayLabel}
    </span>
    {#if currentSummary.dirty}
      <span
        class="branch-dirty-dot"
        data-testid="toolbar-branch-dirty-indicator"
        title="工作区存在未提交改动"
        aria-label="工作区存在未提交改动"
      >
        ●
      </span>
    {/if}
    {#if currentSummary.ahead > 0 || currentSummary.behind > 0}
      <span
        class="branch-trigger-delta"
        data-testid="toolbar-branch-ahead-behind"
      >
        {#if currentSummary.ahead > 0}
          <span>↑{currentSummary.ahead}</span>
        {/if}
        {#if currentSummary.behind > 0}
          <span>↓{currentSummary.behind}</span>
        {/if}
      </span>
    {/if}
    <span class="branch-trigger-caret" aria-hidden="true">▾</span>
  </button>

  {#if dropdownOpen}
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
            {@const itemDisabled =
              item.isHead || !checkoutCapability.enabled}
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
              disabled={itemDisabled}
              aria-disabled={itemDisabled ? 'true' : undefined}
              title={item.isHead
                ? `当前已检出分支 ${item.shortName}`
                : checkoutCapability.enabled
                  ? `检出分支 ${item.shortName}`
                  : (checkoutCapability.reason ?? `无法检出 ${item.shortName}`)}
              onclick={() => void handleCheckoutItemClick(item)}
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
        onclick={() => openCreateDialog(triggerBtnEl, defaultStartPoint)}
      >
        <span>New Branch…</span>
        {#if newBranchCapability.shortcutLabel}
          <kbd class="branch-shortcut-kbd">
            {newBranchCapability.shortcutLabel}
          </kbd>
        {/if}
      </button>
    </div>
  {/if}
</div>

{#if isDialogOpen}
  <div class="branch-dialog-layer" data-testid="new-branch-dialog-layer">
    <button
      type="button"
      class="branch-dialog-backdrop"
      tabindex={-1}
      aria-label="关闭新建分支对话框"
      data-testid="new-branch-dialog-backdrop"
      onclick={() => closeCreateDialog(true)}
    ></button>

    <div
      class="branch-dialog"
      role="dialog"
      aria-modal="true"
      aria-labelledby="new-branch-dialog-title"
      data-testid="new-branch-dialog"
      data-focus-scope="text_input"
    >
      <header class="branch-dialog-header">
        <h2 id="new-branch-dialog-title" class="branch-dialog-title">
          New Branch
        </h2>
        <button
          type="button"
          class="branch-dialog-close-btn"
          data-testid="new-branch-close-btn"
          aria-label="关闭"
          onclick={() => closeCreateDialog(true)}
        >
          Esc
        </button>
      </header>

      <form
        class="branch-dialog-form"
        data-testid="new-branch-form"
        onsubmit={handleFormSubmit}
      >
        <div class="branch-field">
          <label class="branch-field-label" for="new-branch-name-input">
            分支名称
          </label>
          <input
            id="new-branch-name-input"
            type="text"
            class={[
              'branch-text-input',
              showNameError && 'branch-text-input-invalid',
            ]}
            data-testid="new-branch-name-input"
            placeholder="例如 feat/toolbar-sync"
            value={branchNameInput}
            disabled={submittingCreate}
            aria-invalid={showNameError ? 'true' : 'false'}
            aria-describedby={showNameError ? 'new-branch-name-error' : undefined}
            {@attach (node) => {
              nameInputEl = node;
              return () => {
                nameInputEl = null;
              };
            }}
            oninput={(event) => {
              branchNameInput = event.currentTarget.value;
              branchNameTouched = true;
              if (submitError !== null) {
                submitError = null;
              }
            }}
            onkeydown={handleDialogFieldKeyDown}
          />
          {#if showNameError && nameValidation.error}
            <p
              id="new-branch-name-error"
              class="branch-field-error"
              role="alert"
              data-testid="new-branch-name-error"
            >
              {nameValidation.error}
            </p>
          {/if}
        </div>

        <div class="branch-field">
          <label class="branch-field-label" for="new-branch-start-point-select">
            起点（可选，留空默认当前 HEAD）
          </label>
          <select
            id="new-branch-start-point-select"
            class="branch-select-input"
            data-testid="new-branch-start-point-select"
            value={startPointSelect}
            disabled={submittingCreate}
            onchange={(event) => {
              startPointSelect = event.currentTarget.value;
              if (startPointSelect !== CUSTOM_START_POINT_SENTINEL) {
                customStartPoint = '';
              }
              if (submitError !== null) {
                submitError = null;
              }
            }}
            onkeydown={handleDialogFieldKeyDown}
          >
            <option value="">
              当前 HEAD（{currentSummary.displayLabel}）
            </option>
            {#each localBranchItems as branch (branch.fullName)}
              <option value={branch.fullName}>
                {branch.shortName}{branch.isHead ? ' (HEAD)' : ''}
              </option>
            {/each}
            <option value={CUSTOM_START_POINT_SENTINEL}>
              自定义引用 / 提交 SHA…
            </option>
          </select>

          {#if startPointSelect === CUSTOM_START_POINT_SENTINEL}
            <input
              type="text"
              class={[
                'branch-text-input',
                !startPointValidation.valid && 'branch-text-input-invalid',
              ]}
              data-testid="new-branch-start-point-custom-input"
              aria-label="自定义起点引用或提交 SHA"
              placeholder="输入分支、标签名或提交 SHA（留空则使用当前 HEAD）"
              value={customStartPoint}
              disabled={submittingCreate}
              oninput={(event) => {
                customStartPoint = event.currentTarget.value;
                if (submitError !== null) {
                  submitError = null;
                }
              }}
              onkeydown={handleDialogFieldKeyDown}
            />
          {/if}

          {#if !startPointValidation.valid && startPointValidation.error}
            <p
              class="branch-field-error"
              role="alert"
              data-testid="new-branch-start-point-error"
            >
              {startPointValidation.error}
            </p>
          {/if}
        </div>

        <label class="branch-checkbox-row" for="new-branch-checkout-checkbox">
          <input
            id="new-branch-checkout-checkbox"
            type="checkbox"
            data-testid="new-branch-checkout-checkbox"
            checked={checkoutAfterCreate}
            disabled={submittingCreate}
            onchange={(event) => {
              checkoutAfterCreate = event.currentTarget.checked;
            }}
          />
          <span>创建后立即检出该分支（Checkout after create）</span>
        </label>

        {#if submitError !== null}
          <div
            class="branch-submit-error"
            role="alert"
            data-testid="new-branch-submit-error"
            data-error-code={submitError.code}
          >
            创建分支失败 [{submitError.code}]：{submitError.message}
          </div>
        {/if}

        <footer class="branch-dialog-footer">
          <button
            type="button"
            class="branch-dialog-btn"
            data-testid="new-branch-cancel-btn"
            onclick={() => closeCreateDialog(true)}
          >
            取消
          </button>
          <button
            type="button"
            class="branch-dialog-btn branch-dialog-btn-primary"
            data-testid="new-branch-submit-btn"
            disabled={!canSubmitCreate}
            aria-disabled={!canSubmitCreate ? 'true' : undefined}
            aria-busy={submittingCreate ? 'true' : undefined}
            onclick={() => void handleCreateSubmit()}
          >
            {submittingCreate ? '创建中…' : '创建分支'}
          </button>
        </footer>
      </form>
    </div>
  </div>
{/if}

<style>
  .toolbar-branch-root {
    position: relative;
    display: inline-flex;
    align-items: center;
    flex-shrink: 0;
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    line-height: var(--line-height-base);
    color: var(--text-primary);
  }

  .branch-trigger-btn {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1);
    max-width: 240px;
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
    flex-shrink: 0;
  }

  .branch-trigger-btn:hover:not(:disabled) {
    background: var(--bg-surface-hover);
    border-color: var(--border-strong);
  }

  .branch-trigger-btn:focus-visible,
  .branch-dropdown-item:focus-visible,
  .branch-new-entry-btn:focus-visible,
  .branch-dialog-btn:focus-visible,
  .branch-dialog-close-btn:focus-visible {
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
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
    border-color: var(--status-warning-text);
  }

  .branch-trigger-prefix,
  .branch-trigger-caret {
    flex-shrink: 0;
    color: var(--text-muted);
  }

  .branch-trigger-label {
    font-family: var(--font-mono);
    font-weight: 600;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .branch-dirty-dot {
    color: var(--status-warning-text);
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

  .branch-dialog-layer {
    position: fixed;
    inset: 0;
    z-index: 60;
    display: flex;
    align-items: center;
    justify-content: center;
    padding: var(--space-3);
  }

  .branch-dialog-backdrop {
    position: absolute;
    inset: 0;
    border: none;
    background: rgba(0, 0, 0, 0.42);
    cursor: default;
  }

  .branch-dialog {
    position: relative;
    z-index: 1;
    width: 100%;
    max-width: 440px;
    border: var(--space-hairline) solid var(--border-strong);
    border-radius: var(--radius-md);
    background: var(--bg-panel);
    color: var(--text-primary);
    box-shadow: 0 16px 40px rgba(0, 0, 0, 0.25);
    overflow: hidden;
  }

  .branch-dialog-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding: var(--space-2) var(--space-3);
    background: var(--bg-toolbar);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
  }

  .branch-dialog-title {
    margin: 0;
    font-size: var(--font-size-md);
    font-weight: 600;
  }

  .branch-dialog-close-btn {
    padding: var(--space-half) var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    color: var(--text-secondary);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    cursor: pointer;
  }

  .branch-dialog-form {
    display: flex;
    flex-direction: column;
    gap: var(--space-3);
    padding: var(--space-3);
  }

  .branch-field {
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
  }

  .branch-field-label {
    font-size: var(--font-size-xs);
    font-weight: 600;
    color: var(--text-secondary);
  }

  .branch-text-input,
  .branch-select-input {
    width: 100%;
    box-sizing: border-box;
    padding: var(--space-1) var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-input);
    color: var(--text-primary);
    font-family: var(--font-mono);
    font-size: var(--font-size-sm);
  }

  .branch-text-input:focus,
  .branch-select-input:focus {
    outline: none;
    border-color: var(--accent-primary);
    box-shadow: var(--focus-ring);
  }

  .branch-text-input-invalid {
    border-color: var(--status-error-text);
  }

  .branch-field-error {
    margin: 0;
    color: var(--status-error-text);
    font-size: var(--font-size-xs);
  }

  .branch-checkbox-row {
    display: inline-flex;
    align-items: center;
    gap: var(--space-2);
    font-size: var(--font-size-sm);
    color: var(--text-primary);
    cursor: pointer;
  }

  .branch-submit-error {
    padding: var(--space-2);
    border-radius: var(--radius-sm);
    background: var(--status-error-bg);
    color: var(--status-error-text);
    font-size: var(--font-size-xs);
  }

  .branch-dialog-footer {
    display: flex;
    align-items: center;
    justify-content: flex-end;
    gap: var(--space-2);
    padding-top: var(--space-1);
    border-top: var(--space-hairline) solid var(--border-subtle);
  }

  .branch-dialog-btn {
    padding: var(--space-1) var(--space-3);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-sm);
    font-weight: 500;
    cursor: pointer;
    white-space: nowrap;
  }

  .branch-dialog-btn:hover:not(:disabled) {
    background: var(--bg-surface-hover);
    border-color: var(--border-strong);
  }

  .branch-dialog-btn:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }

  .branch-dialog-btn-primary {
    background: var(--accent-primary);
    border-color: var(--accent-primary);
    color: var(--accent-contrast);
  }

  .branch-dialog-btn-primary:hover:not(:disabled) {
    opacity: 0.92;
  }
</style>
