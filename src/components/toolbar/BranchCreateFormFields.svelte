<script lang="ts">
  // 新建分支对话框表单输入与错误反馈区块：承载远端跟踪提示、分支名称、起点选择/自定义输入、立即检出选项与结构化失败提示。
  import type { CommandError } from '$lib/ipc';
  import type { ShellNoticePayload } from '../../app/branch-operation-feedback';
  import {
    CUSTOM_START_POINT_SENTINEL,
    type BranchCurrentSummary,
    type BranchDropdownItem,
  } from './Branch.types';
  import type { BranchCreateDialogValidationState } from './branchCreateDialogModel';

  interface BranchCreateFormFieldsProps {
    currentSummary: BranchCurrentSummary;
    localBranchItems: readonly BranchDropdownItem[];
    branchNameInput: string;
    startPointSelect: string;
    customStartPoint: string;
    checkoutAfterCreate: boolean;
    trackUpstreamMode: boolean;
    trackingUpstreamLabel: string | null;
    submittingCreate: boolean;
    validation: BranchCreateDialogValidationState;
    submitError: CommandError | null;
    submitErrorFeedback: ShellNoticePayload | null;
    onNameInputReady: (el: HTMLInputElement | null) => void;
    onBranchNameInput: (nextName: string) => void;
    onStartPointSelectChange: (nextSelect: string) => void;
    onCustomStartPointInput: (nextCustom: string) => void;
    onCheckoutAfterCreateChange: (checked: boolean) => void;
    onFieldKeyDown: (event: KeyboardEvent) => void;
  }

  let {
    currentSummary,
    localBranchItems,
    branchNameInput,
    startPointSelect,
    customStartPoint,
    checkoutAfterCreate,
    trackUpstreamMode,
    trackingUpstreamLabel,
    submittingCreate,
    validation,
    submitError,
    submitErrorFeedback,
    onNameInputReady,
    onBranchNameInput,
    onStartPointSelectChange,
    onCustomStartPointInput,
    onCheckoutAfterCreateChange,
    onFieldKeyDown,
  }: BranchCreateFormFieldsProps = $props();

  const hasStartPointError = $derived<boolean>(
    !validation.startPointValidation.valid &&
      Boolean(validation.startPointValidation.error),
  );
</script>

{#if trackUpstreamMode && trackingUpstreamLabel}
  <div
    class="branch-tracking-hint"
    role="status"
    data-testid="new-branch-track-upstream-hint"
    data-upstream-ref={validation.effectiveRawStartPoint ?? ''}
  >
    <strong class="branch-tracking-hint-title">
      将跟踪上游远端分支：{trackingUpstreamLabel}
    </strong>
    <p class="branch-tracking-hint-desc">
      创建后将自动建立本地分支与该远端分支的 upstream 跟踪关系。
    </p>
  </div>
{/if}

<div class="branch-field">
  <label class="branch-field-label" for="new-branch-name-input">
    分支名称
  </label>
  <input
    id="new-branch-name-input"
    type="text"
    class={[
      'branch-text-input',
      validation.showNameError && 'branch-text-input-invalid',
    ]}
    data-testid="new-branch-name-input"
    placeholder="例如 feat/toolbar-sync"
    value={branchNameInput}
    disabled={submittingCreate}
    aria-invalid={validation.showNameError ? 'true' : 'false'}
    aria-describedby={validation.showNameError ? 'new-branch-name-error' : undefined}
    {@attach (node) => {
      onNameInputReady(node);
      return () => {
        onNameInputReady(null);
      };
    }}
    oninput={(event) => {
      onBranchNameInput(event.currentTarget.value);
    }}
    onkeydown={onFieldKeyDown}
  />
  {#if validation.showNameError && validation.nameValidation.error}
    <p
      id="new-branch-name-error"
      class="branch-field-error"
      role="alert"
      data-testid="new-branch-name-error"
    >
      {validation.nameValidation.error}
    </p>
  {/if}
</div>

<div class="branch-field">
  <label class="branch-field-label" for="new-branch-start-point-select">
    {trackUpstreamMode
      ? '上游远端分支起点'
      : '起点（可选，留空默认当前 HEAD）'}
  </label>
  <select
    id="new-branch-start-point-select"
    class="branch-select-input"
    data-testid="new-branch-start-point-select"
    value={startPointSelect}
    disabled={submittingCreate || trackUpstreamMode}
    onchange={(event) => {
      onStartPointSelectChange(event.currentTarget.value);
    }}
    onkeydown={onFieldKeyDown}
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
        !validation.startPointValidation.valid && 'branch-text-input-invalid',
      ]}
      data-testid="new-branch-start-point-custom-input"
      aria-label="自定义起点引用或提交 SHA"
      aria-invalid={hasStartPointError ? 'true' : undefined}
      aria-describedby={hasStartPointError ? 'new-branch-start-point-error' : undefined}
      placeholder="输入分支、标签名或提交 SHA（留空则使用当前 HEAD）"
      value={customStartPoint}
      disabled={submittingCreate || trackUpstreamMode}
      oninput={(event) => {
        onCustomStartPointInput(event.currentTarget.value);
      }}
      onkeydown={onFieldKeyDown}
    />
  {/if}

  {#if hasStartPointError && validation.startPointValidation.error}
    <p
      id="new-branch-start-point-error"
      class="branch-field-error"
      role="alert"
      data-testid="new-branch-start-point-error"
    >
      {validation.startPointValidation.error}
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
    aria-invalid={!validation.unbornCheckoutConflict.valid ? 'true' : 'false'}
    aria-describedby={!validation.unbornCheckoutConflict.valid ? 'new-branch-unborn-checkout-error' : undefined}
    onchange={(event) => {
      onCheckoutAfterCreateChange(event.currentTarget.checked);
    }}
  />
  <span>创建后立即检出该分支（Checkout after create）</span>
</label>

{#if !validation.unbornCheckoutConflict.valid && validation.unbornCheckoutConflict.error}
  <p
    id="new-branch-unborn-checkout-error"
    class="branch-field-error"
    role="alert"
    data-testid="new-branch-unborn-checkout-error"
  >
    {validation.unbornCheckoutConflict.error}
  </p>
{/if}

{#if submitError !== null}
  <div
    class="branch-submit-error"
    role="alert"
    aria-live="assertive"
    data-testid="new-branch-submit-error"
    data-error-code={submitError.code}
  >
    {#if submitErrorFeedback?.title}
      <strong class="branch-submit-error-title">{submitErrorFeedback.title}</strong>
    {/if}
    <p class="branch-submit-error-message">
      创建分支失败 [{submitError.code}]：{submitError.message}
    </p>
    {#if submitErrorFeedback?.nextStep}
      <p
        class="branch-submit-error-next"
        data-testid="new-branch-submit-error-next-step"
      >
        下一步：{submitErrorFeedback.nextStep}
      </p>
    {/if}
  </div>
{/if}

<style>
  .branch-tracking-hint {
    display: flex;
    flex-direction: column;
    gap: var(--space-half);
    padding: var(--space-2);
    border: var(--space-hairline) solid var(--branch-direction-border);
    border-radius: var(--radius-sm);
    background: var(--branch-direction-bg);
    color: var(--branch-direction-text);
  }

  .branch-tracking-hint-title {
    font-size: var(--font-size-xs);
    font-weight: 600;
    font-family: var(--font-mono);
    word-break: break-all;
  }

  .branch-tracking-hint-desc {
    margin: 0;
    font-size: var(--font-size-xs);
    color: var(--text-secondary);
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
    display: flex;
    align-items: flex-start;
    gap: var(--space-2);
    font-size: var(--font-size-sm);
    color: var(--text-primary);
    cursor: pointer;
  }

  .branch-submit-error {
    display: flex;
    flex-direction: column;
    gap: var(--space-half);
    padding: var(--space-2);
    border: var(--space-hairline) solid var(--branch-notice-error-border);
    border-radius: var(--radius-sm);
    background: var(--branch-notice-error-bg);
    color: var(--branch-notice-error-text);
    font-size: var(--font-size-xs);
    line-height: var(--line-height-base);
    word-break: break-word;
  }

  .branch-submit-error-title {
    font-weight: 600;
  }

  .branch-submit-error-message,
  .branch-submit-error-next {
    margin: 0;
  }

  .branch-submit-error-next {
    color: var(--text-primary);
  }
</style>
