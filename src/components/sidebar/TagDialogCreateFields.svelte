<script lang="ts">
  // 创建标签模式表单体（12E.2）：标签名称、目标提交/引用锁定、轻量/附注切换、附注说明与签名选项
  import type { TagKind } from '$lib/ipc';
  import type {
    FrozenTagCreateTarget,
    TagCreateTargetDrift,
  } from './tag-dialog-guards';
  import type {
    TagCreateTargetOption,
    TagCreateTargetPreset,
    TagCreateValidationResult,
  } from './tags-model';

  interface TagDialogCreateFieldsProps {
    lockedPreset: TagCreateTargetPreset | null;
    createTargetOptions: readonly TagCreateTargetOption[];
    frozenCreateTarget?: FrozenTagCreateTarget | null;
    createTargetDrift?: TagCreateTargetDrift;
    tagName: string;
    tagKind: TagKind;
    selectedTargetId: string;
    tagMessage: string;
    tagSign: boolean;
    tagSigningKey: string;
    createValidation: TagCreateValidationResult;
    isWriteBlocked: boolean;
    onNameInputMount?: (el: HTMLInputElement | null) => void;
    onTagNameChange: (val: string) => void;
    onTargetIdChange: (val: string) => void;
    onReconfirmCreateTarget?: () => void;
    onTagKindChange: (kind: TagKind) => void;
    onTagMessageChange: (val: string) => void;
    onTagSignChange: (checked: boolean) => void;
    onTagSigningKeyChange: (val: string) => void;
  }

  let {
    lockedPreset,
    createTargetOptions,
    frozenCreateTarget = null,
    createTargetDrift = {
      drifted: false,
      kind: 'none',
      reason: null,
      latestOption: null,
    },
    tagName,
    tagKind,
    selectedTargetId,
    tagMessage,
    tagSign,
    tagSigningKey,
    createValidation,
    isWriteBlocked,
    onNameInputMount = undefined,
    onTagNameChange,
    onTargetIdChange,
    onReconfirmCreateTarget = undefined,
    onTagKindChange,
    onTagMessageChange,
    onTagSignChange,
    onTagSigningKeyChange,
  }: TagDialogCreateFieldsProps = $props();

  const hasSelectedOptionInLiveList = $derived<boolean>(
    createTargetOptions.some((opt) => opt.id === selectedTargetId),
  );
</script>

<p class="tag-dialog-intro">
  基于明确锁定的目标提交 OID 创建本地标签（禁止覆盖已有重名标签）。
</p>

<label class="tag-field">
  <span class="tag-field-label">标签名称（必填）</span>
  <input
    {@attach (node) => {
      onNameInputMount?.(node);
      return () => {
        onNameInputMount?.(null);
      };
    }}
    type="text"
    class="tag-input tag-input-mono"
    data-testid="tag-create-name-input"
    placeholder="例如 v1.2.0 或 release/2027.01"
    value={tagName}
    disabled={isWriteBlocked}
    oninput={(event) => onTagNameChange(event.currentTarget.value)}
  />
  {#if tagName.length > 0 && createValidation.nameError}
    <span class="tag-field-error" data-testid="tag-create-name-error">
      {createValidation.nameError}
    </span>
  {/if}
</label>

{#if lockedPreset !== null}
  <dl class="tag-summary-box" data-testid="tag-create-locked-target">
    <div class="tag-summary-row">
      <dt>目标提交</dt>
      <dd data-testid="tag-create-target-oid">
        <code>{lockedPreset.expectedTargetOid.slice(0, 7)}</code>
        <span class="tag-full-oid">{lockedPreset.expectedTargetOid}</span>
      </dd>
    </div>
    {#if lockedPreset.subject}
      <div class="tag-summary-row">
        <dt>提交说明</dt>
        <dd>{lockedPreset.subject}</dd>
      </div>
    {/if}
  </dl>
{:else}
  <label class="tag-field">
    <span class="tag-field-label">目标引用 / 提交</span>
    <select
      class="tag-select"
      data-testid="tag-create-target-select"
      value={selectedTargetId}
      disabled={isWriteBlocked || createTargetOptions.length === 0}
      onchange={(event) => onTargetIdChange(event.currentTarget.value)}
    >
      {#if createTargetOptions.length === 0 && frozenCreateTarget === null}
        <option value="">当前仓库尚无有效提交</option>
      {:else}
        {#if frozenCreateTarget !== null && !hasSelectedOptionInLiveList}
          <option value={selectedTargetId} disabled>
            （原目标已失效：{frozenCreateTarget.displayLabel}）
          </option>
        {/if}
        {#each createTargetOptions as opt (opt.id)}
          <option value={opt.id}>{opt.label}</option>
        {/each}
      {/if}
    </select>
    {#if frozenCreateTarget !== null}
      <div class="tag-frozen-hint" data-testid="tag-create-frozen-oid">
        已锁定目标：<code>{frozenCreateTarget.targetRef}</code> @
        <code>{frozenCreateTarget.expectedTargetOid.slice(0, 7)}</code>
      </div>
    {/if}
    {#if createTargetDrift.drifted && createTargetDrift.reason}
      <div
        class="tag-drift-warning"
        role="alert"
        data-testid="tag-create-target-drift"
        data-drift-kind={createTargetDrift.kind}
      >
        <span>{createTargetDrift.reason}</span>
        {#if createTargetDrift.kind === 'target_moved' && createTargetDrift.latestOption !== null && onReconfirmCreateTarget !== undefined}
          <button
            type="button"
            class="tag-drift-reconfirm-btn"
            data-testid="tag-create-reconfirm-target-btn"
            disabled={isWriteBlocked}
            onclick={onReconfirmCreateTarget}
          >
            重新确认最新提交（{createTargetDrift.latestOption.expectedTargetOid.slice(0, 7)}）
          </button>
        {/if}
      </div>
    {/if}
    {#if createValidation.targetError}
      <span class="tag-field-error" data-testid="tag-create-target-error">
        {createValidation.targetError}
      </span>
    {/if}
  </label>
{/if}

<fieldset class="tag-kind-group" data-testid="tag-create-kind-group">
  <legend class="tag-field-label">标签类型</legend>
  <div class="tag-kind-options">
    <label class="tag-radio-option">
      <input
        type="radio"
        name="tag-kind"
        value="Annotated"
        checked={tagKind === 'Annotated'}
        disabled={isWriteBlocked}
        data-testid="tag-kind-annotated-radio"
        onchange={() => onTagKindChange('Annotated')}
      />
      <span>附注标签（Annotated，含说明、打标人与可选签名）</span>
    </label>
    <label class="tag-radio-option">
      <input
        type="radio"
        name="tag-kind"
        value="Lightweight"
        checked={tagKind === 'Lightweight'}
        disabled={isWriteBlocked}
        data-testid="tag-kind-lightweight-radio"
        onchange={() => onTagKindChange('Lightweight')}
      />
      <span>轻量标签（Lightweight，仅指向提交对象）</span>
    </label>
  </div>
</fieldset>

{#if tagKind === 'Annotated'}
  <label class="tag-field">
    <span class="tag-field-label">附注说明（必填）</span>
    <textarea
      class="tag-textarea"
      rows={3}
      data-testid="tag-create-message-input"
      placeholder="输入本次发布说明或标签附注…"
      value={tagMessage}
      disabled={isWriteBlocked}
      oninput={(event) => onTagMessageChange(event.currentTarget.value)}
    ></textarea>
    {#if createValidation.messageError}
      <span class="tag-field-error" data-testid="tag-create-message-error">
        {createValidation.messageError}
      </span>
    {/if}
  </label>

  <label class="tag-checkbox">
    <input
      type="checkbox"
      checked={tagSign}
      disabled={isWriteBlocked}
      data-testid="tag-create-sign-checkbox"
      onchange={(event) => onTagSignChange(event.currentTarget.checked)}
    />
    <span>使用 GPG / SSH 签名此附注标签（未勾选时强制禁用仓库默认自动签名）</span>
  </label>

  {#if tagSign}
    <label class="tag-field">
      <span class="tag-field-label">指定签名密钥（可选，留空使用 Git 默认密钥）</span>
      <input
        type="text"
        class="tag-input tag-input-mono"
        data-testid="tag-create-signing-key-input"
        placeholder="例如密钥 ID 或指纹"
        value={tagSigningKey}
        disabled={isWriteBlocked}
        oninput={(event) => onTagSigningKeyChange(event.currentTarget.value)}
      />
      {#if createValidation.signingKeyError}
        <span class="tag-field-error" data-testid="tag-create-signing-key-error">
          {createValidation.signingKeyError}
        </span>
      {/if}
    </label>
  {/if}
{/if}

<style>
  .tag-dialog-intro {
    margin: 0;
    font-size: var(--font-size-xs);
    color: var(--text-secondary);
    line-height: var(--line-height-base);
  }

  .tag-field {
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
    font-size: var(--font-size-xs);
  }

  .tag-field-label {
    color: var(--text-secondary);
    font-weight: 600;
  }

  .tag-input,
  .tag-select,
  .tag-textarea {
    width: 100%;
    padding: var(--space-1-5) var(--space-2);
    border: var(--space-hairline) solid var(--border-strong);
    border-radius: var(--radius-sm);
    background: var(--bg-input);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-sm);
    box-sizing: border-box;
  }

  .tag-textarea {
    resize: vertical;
    min-height: 68px;
  }

  .tag-input-mono {
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
  }

  .tag-input:focus-visible,
  .tag-select:focus-visible,
  .tag-textarea:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .tag-field-error {
    color: var(--status-error-text);
    font-size: var(--font-size-xs);
  }

  .tag-frozen-hint {
    color: var(--text-muted);
    font-size: var(--font-size-xs);
  }

  .tag-drift-warning {
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
    padding: var(--space-2);
    border: var(--space-hairline) solid var(--branch-notice-warning-border);
    border-radius: var(--radius-sm);
    background: var(--branch-notice-warning-bg);
    color: var(--branch-notice-warning-text);
    font-size: var(--font-size-xs);
    line-height: var(--line-height-base);
  }

  .tag-drift-reconfirm-btn {
    align-self: flex-start;
    padding: var(--space-half) var(--space-2);
    border: var(--space-hairline) solid currentColor;
    border-radius: var(--radius-sm);
    background: transparent;
    color: inherit;
    font-size: var(--font-size-xs);
    cursor: pointer;
  }

  .tag-kind-group {
    margin: 0;
    padding: var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
  }

  .tag-kind-options {
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
  }

  .tag-radio-option,
  .tag-checkbox {
    display: flex;
    align-items: flex-start;
    gap: var(--space-2);
    font-size: var(--font-size-xs);
    color: var(--text-primary);
    cursor: pointer;
  }

  .tag-summary-box {
    margin: 0;
    padding: var(--branch-summary-pad-y) var(--branch-summary-pad-x);
    border: var(--space-hairline) solid var(--branch-summary-border);
    border-radius: var(--radius-sm);
    background: var(--branch-summary-bg);
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
    font-size: var(--font-size-xs);
  }

  .tag-summary-row {
    display: flex;
    align-items: baseline;
    gap: var(--space-2);
  }

  .tag-summary-row dt {
    width: var(--branch-summary-label-width);
    flex-shrink: 0;
    color: var(--text-muted);
    font-weight: 600;
  }

  .tag-summary-row dd {
    margin: 0;
    min-width: 0;
    flex: 1;
    display: flex;
    flex-wrap: wrap;
    align-items: baseline;
    gap: var(--space-1);
    word-break: break-word;
  }

  .tag-full-oid {
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    color: var(--text-muted);
    word-break: break-all;
  }
</style>
