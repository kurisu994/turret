<script lang="ts">
  // 单仓身份字段卡片：统一承载来源徽标、继承/工作树生效对照、字段编辑控件与逐项写入结果局部反馈
  import type {
    GpgSignSetting,
    RepoIdentityFieldWriteResult,
    RepoIdentityGpgSignField,
    RepoIdentityPatchOp,
    RepoIdentityStringField,
  } from '$lib/ipc_m11';
  import {
    formatGpgSignEffectiveLabel,
    formatGpgSignSettingLabel,
    formatIdentityOriginDescription,
    formatIdentityOriginLabel,
    formatPatchOpLabel,
  } from './repoIdentityModel';

  interface RepoIdentityStringFieldCardProps {
    kind: 'string';
    field: 'userName' | 'userEmail';
    gitConfigKey: 'user.name' | 'user.email';
    labelText: string;
    inputModeAttr?: 'email';
    snapshotField: RepoIdentityStringField;
    hasWorktreeOverride: boolean;
    modeId: string;
    controlId: string;
    mode: RepoIdentityPatchOp;
    value: string;
    disabled: boolean;
    result: RepoIdentityFieldWriteResult | null;
    onModeChange: (rawMode: string) => void;
    onValueChange: (nextValue: string) => void;
  }

  interface RepoIdentityGpgSignFieldCardProps {
    kind: 'gpgSign';
    field: 'gpgSign';
    gitConfigKey: 'commit.gpgSign';
    labelText: string;
    snapshotField: RepoIdentityGpgSignField;
    hasWorktreeOverride: boolean;
    modeId: string;
    controlId: string;
    mode: RepoIdentityPatchOp;
    value: GpgSignSetting;
    disabled: boolean;
    result: RepoIdentityFieldWriteResult | null;
    onModeChange: (rawMode: string) => void;
    onValueChange: (rawSetting: string) => void;
  }

  type RepoIdentityFieldCardProps =
    | RepoIdentityStringFieldCardProps
    | RepoIdentityGpgSignFieldCardProps;

  let props: RepoIdentityFieldCardProps = $props();

  const origin = $derived(props.snapshotField.origin);

  const effectiveMetaLabel = $derived(
    props.kind === 'string'
      ? props.hasWorktreeOverride
        ? '当前工作树生效值（config.worktree）'
        : '当前生效值'
      : props.hasWorktreeOverride
        ? '当前工作树生效状态（config.worktree）'
        : '当前生效状态',
  );

  const effectiveMetaValue = $derived(
    props.kind === 'string'
      ? (props.snapshotField.effectiveValue ?? '（未设置）')
      : formatGpgSignEffectiveLabel(props.snapshotField.effectiveEnabled),
  );

  const localMetaValue = $derived(
    props.kind === 'string'
      ? (props.snapshotField.localValue ??
          (props.hasWorktreeOverride
            ? '未在公共 .git/config 设置（当前由 config.worktree 覆盖）'
            : '无（遵循上级继承）'))
      : props.hasWorktreeOverride && props.snapshotField.localSetting === 'Inherit'
        ? '未在公共 .git/config 设置（当前由 config.worktree 覆盖）'
        : formatGpgSignSettingLabel(props.snapshotField.localSetting),
  );
</script>

<div class="identity-card" data-field={props.field}>
  <div class="card-header">
    <div class="card-heading">
      <label class="field-label" for={props.controlId}>
        {props.labelText} (<code>{props.gitConfigKey}</code>)
      </label>
      <span
        class={[
          'origin-badge',
          origin === 'Local'
            ? 'origin-badge-local'
            : origin === 'Unset'
              ? 'origin-badge-unset'
              : 'origin-badge-inherited',
        ]}
        data-testid={`repo-identity-${props.field}-origin`}
        data-origin={origin}
        title={formatIdentityOriginDescription(origin)}
      >
        {formatIdentityOriginLabel(origin)}
      </span>
    </div>

    <div class="mode-control">
      <label class="mode-label" for={props.modeId}>变更方式</label>
      <select
        id={props.modeId}
        class="field-select mode-select"
        data-testid={`repo-identity-${props.field}-mode`}
        value={props.mode}
        disabled={props.disabled}
        onchange={(event) => props.onModeChange(event.currentTarget.value)}
      >
        <option value="keep">保持不变</option>
        <option value="set">设置本地值</option>
        <option value="clear">清除本地覆盖</option>
      </select>
    </div>
  </div>

  <div class="meta-grid">
    <div class="meta-item">
      <span class="meta-label">{effectiveMetaLabel}</span>
      <span
        class="meta-value"
        data-testid={`repo-identity-${props.field}-effective`}
      >
        {effectiveMetaValue}
      </span>
    </div>
    <div class="meta-item">
      <span class="meta-label">公共本地配置值（--local）</span>
      <span class="meta-value meta-value-secondary">
        {localMetaValue}
      </span>
    </div>
  </div>

  <div class="field-group">
    {#if props.kind === 'string'}
      <input
        id={props.controlId}
        type="text"
        inputmode={props.inputModeAttr}
        class={[
          'field-input',
          props.mode === 'clear' && 'field-input-clearing',
        ]}
        data-testid={`repo-identity-${props.field}-input`}
        value={props.value}
        placeholder={props.snapshotField.effectiveValue
          ? `当前生效：${props.snapshotField.effectiveValue}（输入将设置本地覆盖）`
          : `输入当前仓库专用 ${props.gitConfigKey}`}
        spellcheck="false"
        autocomplete="off"
        disabled={props.disabled}
        oninput={(event) => props.onValueChange(event.currentTarget.value)}
      />
      <p class="field-hint">
        {#if props.mode === 'clear'}
          {#if props.hasWorktreeOverride}
            保存后将仅清除公共 <code>.git/config</code> 中的 <code>{props.gitConfigKey}</code>；当前工作树专属配置（<code>config.worktree</code>）仍优先覆盖生效值。
          {:else}
            保存后将清除当前仓库的本地 <code>{props.gitConfigKey}</code> 覆盖，恢复继承上级配置。
          {/if}
        {:else if props.mode === 'set'}
          {#if props.hasWorktreeOverride}
            保存后将以 <code>git config --local {props.gitConfigKey}</code> 写入公共 <code>.git/config</code>；但当前工作树专属配置（<code>config.worktree</code>）仍优先于公共本地值。
          {:else}
            保存后将以 <code>git config --local {props.gitConfigKey}</code> 写入上方值。
          {/if}
        {:else if props.hasWorktreeOverride}
          当前工作树存在专属 <code>config.worktree</code> 覆盖，实际生效值优先于公共本地配置（<code>--local</code>）。
        {:else}
          {formatIdentityOriginDescription(origin)}
        {/if}
      </p>
    {:else}
      <select
        id={props.controlId}
        class={[
          'field-select',
          props.mode === 'clear' && 'field-input-clearing',
        ]}
        data-testid="repo-identity-gpgSign-select"
        value={props.value}
        disabled={props.disabled}
        onchange={(event) => props.onValueChange(event.currentTarget.value)}
      >
        <option value="Inherit">继承上级配置 (Inherit)</option>
        <option value="Enabled">强制启用签名 (Enabled)</option>
        <option value="Disabled">强制禁用签名 (Disabled)</option>
      </select>
      <p class="field-hint">
        {#if props.mode === 'clear'}
          {#if props.hasWorktreeOverride}
            保存后将仅清除公共 <code>.git/config</code> 中的 <code>commit.gpgSign</code>；当前工作树专属配置（<code>config.worktree</code>）仍优先覆盖生效状态。
          {:else}
            保存后将清除当前仓库的本地 <code>commit.gpgSign</code> 覆盖，恢复继承上级配置。
          {/if}
        {:else if props.mode === 'set'}
          {#if props.hasWorktreeOverride}
            保存后将按所选三态更新公共 <code>.git/config</code> 中的 <code>commit.gpgSign</code>；但当前工作树专属配置（<code>config.worktree</code>）仍优先于公共本地设置。
          {:else}
            保存后将按所选三态更新当前仓库本地 <code>commit.gpgSign</code> 开关（不改动签名格式或密钥配置）。
          {/if}
        {:else if props.hasWorktreeOverride}
          当前工作树存在专属 <code>config.worktree</code> 覆盖，实际生效状态优先于公共本地配置（<code>--local</code>）。
        {:else}
          {formatIdentityOriginDescription(origin)}
        {/if}
      </p>
    {/if}
  </div>

  {#if props.result !== null}
    <p
      class={[
        'field-result',
        props.result.succeeded
          ? 'field-result-success'
          : 'field-result-error',
      ]}
      role={props.result.succeeded ? 'status' : 'alert'}
      data-testid={`repo-identity-result-${props.field}`}
      data-succeeded={props.result.succeeded ? 'true' : 'false'}
      data-op={props.result.requestedOp}
      data-error-code={props.result.error?.code ?? ''}
    >
      {#if props.result.succeeded}
        <code>{props.gitConfigKey}</code> · {formatPatchOpLabel(props.result.requestedOp)}成功
      {:else}
        <code>{props.gitConfigKey}</code> · {formatPatchOpLabel(props.result.requestedOp)}失败：
        {props.result.error
          ? `[${props.result.error.code}] ${props.result.error.message}`
          : '写入未成功'}
      {/if}
    </p>
  {/if}
</div>

<style>
  .identity-card {
    display: flex;
    flex-direction: column;
    gap: var(--space-2);
    padding: var(--space-2) var(--space-3);
    background: var(--bg-surface);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-md);
  }

  .card-header {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
  }

  .card-heading {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-2);
  }

  .field-label {
    font-size: var(--font-size-sm);
    font-weight: 600;
    color: var(--text-primary);
  }

  .field-label code,
  .field-hint code,
  .field-result code {
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
  }

  .origin-badge {
    display: inline-flex;
    align-items: center;
    padding: var(--space-half) var(--space-2);
    border-radius: var(--radius-pill);
    font-size: var(--font-size-xs);
    font-weight: 600;
  }

  .origin-badge-local {
    background: var(--bg-selected);
    color: var(--accent-primary);
  }

  .origin-badge-inherited {
    background: var(--bg-surface-hover);
    color: var(--text-secondary);
  }

  .origin-badge-unset {
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
  }

  .mode-control {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1);
  }

  .mode-label {
    font-size: var(--font-size-xs);
    color: var(--text-secondary);
    white-space: nowrap;
  }

  .meta-grid {
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
    padding: var(--space-1) var(--space-2);
    border-radius: var(--radius-sm);
    background: var(--bg-panel);
    border: var(--space-hairline) solid var(--border-subtle);
  }

  .meta-item {
    display: flex;
    align-items: baseline;
    gap: var(--space-2);
    min-width: 0;
  }

  .meta-label {
    flex: 0 0 var(--meta-label-width);
    font-size: var(--font-size-xs);
    color: var(--text-muted);
  }

  .meta-value {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    color: var(--text-primary);
  }

  .meta-value-secondary {
    color: var(--text-secondary);
  }

  .field-group {
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
  }

  .field-input,
  .field-select {
    width: 100%;
    box-sizing: border-box;
    padding: var(--space-1) var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-input);
    color: var(--text-primary);
    font-size: var(--font-size-sm);
  }

  .field-input {
    font-family: var(--font-mono);
  }

  .field-select {
    font-family: var(--font-sans);
  }

  .mode-select {
    width: auto;
  }

  .field-input:focus,
  .field-select:focus {
    outline: none;
    border-color: var(--accent-primary);
    box-shadow: var(--focus-ring);
  }

  .field-input:disabled,
  .field-select:disabled {
    opacity: 0.6;
    cursor: not-allowed;
  }

  .field-input-clearing {
    opacity: 0.65;
    border-style: dashed;
  }

  .field-hint {
    margin: 0;
    font-size: var(--font-size-xs);
    color: var(--text-muted);
  }

  .field-result {
    margin: 0;
    padding: var(--space-1) var(--space-2);
    border-radius: var(--radius-sm);
    font-size: var(--font-size-xs);
  }

  .field-result-success {
    background: var(--status-success-bg);
    color: var(--status-success-text);
  }

  .field-result-error {
    background: var(--status-error-bg);
    color: var(--status-error-text);
  }
</style>
