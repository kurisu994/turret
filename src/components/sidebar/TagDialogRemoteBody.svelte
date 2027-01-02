<script lang="ts">
  // 标签删除与远端操作表单体（12E.2）：delete_local / push / 两阶段 delete_remote
  import type {
    PrepareTagDeleteRemoteResponse,
    RemoteEntry,
    TagEntry,
  } from '$lib/ipc';
  import type {
    TagDeleteRemoteExecutionResult,
    TagPushExecutionResult,
  } from '../../app/tag-operations';
  import TagPushResultList from './TagPushResultList.svelte';
  import type {
    FrozenTagPushBaseline,
    RemoteDeletePrepareValidity,
    TagPushDriftResult,
  } from './tag-dialog-guards';
  import {
    formatTagKindLabel,
    type RemotePushTargetResolution,
    type TagDialogRequest,
  } from './tags-model';

  interface TagDialogRemoteBodyProps {
    request: Exclude<TagDialogRequest, { readonly mode: 'create' }>;
    existingTags: readonly TagEntry[];
    readOnlyTags: readonly TagEntry[];
    remotes: readonly RemoteEntry[];
    selectedRemoteName: string;
    selectedRemote: RemoteEntry | null;
    pushTargetResolution: RemotePushTargetResolution;
    frozenPushBaseline: FrozenTagPushBaseline | null;
    pushDrift: TagPushDriftResult;
    remoteDeletePrepareValidity: RemoteDeletePrepareValidity;
    isBusyNow: boolean;
    isWriteBlocked: boolean;
    isNetworkSyncRunning: boolean;
    syncProgressMessage: string | null;
    syncAuthWaiting: boolean;
    syncAuthPromptHint: string | null;
    pushResult: TagPushExecutionResult | null;
    prepareLoading: boolean;
    prepareError: string | null;
    prepareResult: PrepareTagDeleteRemoteResponse | null;
    isRemoteDeleteStage2Ready: boolean;
    hasPrepareHandler: boolean;
    deleteRemoteResult: TagDeleteRemoteExecutionResult | null;
    onRemoteSelectionChange: (remoteName: string) => void;
    onReconfirmPushTarget: () => void;
    onPrepareRemoteDelete: () => void;
    onCancelPrepare: () => void;
  }

  let {
    request,
    existingTags,
    readOnlyTags,
    remotes,
    selectedRemoteName,
    selectedRemote,
    pushTargetResolution,
    frozenPushBaseline,
    pushDrift,
    remoteDeletePrepareValidity,
    isBusyNow,
    isWriteBlocked,
    isNetworkSyncRunning,
    syncProgressMessage,
    syncAuthWaiting,
    syncAuthPromptHint,
    pushResult,
    prepareLoading,
    prepareError,
    prepareResult,
    isRemoteDeleteStage2Ready,
    hasPrepareHandler,
    deleteRemoteResult,
    onRemoteSelectionChange,
    onReconfirmPushTarget,
    onPrepareRemoteDelete,
    onCancelPrepare,
  }: TagDialogRemoteBodyProps = $props();

  const effectivePushCount = $derived<number>(
    frozenPushBaseline !== null
      ? frozenPushBaseline.expectedTags.length
      : existingTags.length,
  );
  const isSinglePushTargetRemoved = $derived<boolean>(
    request.mode === 'push' &&
      request.pushScope === 'single' &&
      frozenPushBaseline?.trackLiveTagList === true &&
      !existingTags.some((item) => item.name === request.tag.name),
  );
  const canReconfirmPushNow = $derived<boolean>(
    selectedRemote !== null &&
      pushTargetResolution.ok &&
      !isWriteBlocked &&
      !isSinglePushTargetRemoved,
  );
</script>

{#if request.mode === 'delete_local'}
  <div
    class="tag-alert tag-alert-warning"
    data-testid="tag-delete-local-scope-warning"
  >
    <strong>仅删除本地标签，不影响远端：</strong>
    此操作仅原子删除当前本地仓库中的 <code>refs/tags/{request.tag.name}</code>，不会删除任何远端仓库上的同名标签，也不会影响同名本地分支。
  </div>

  <dl class="tag-summary-box" data-testid="tag-delete-local-summary">
    <div class="tag-summary-row">
      <dt>标签名称</dt>
      <dd><code>{request.tag.name}</code></dd>
    </div>
    <div class="tag-summary-row">
      <dt>标签类型</dt>
      <dd>{formatTagKindLabel(request.tag.kind)}标签</dd>
    </div>
    <div class="tag-summary-row">
      <dt>标签对象 OID</dt>
      <dd><code>{request.tag.objectOid.slice(0, 12)}</code></dd>
    </div>
    <div class="tag-summary-row">
      <dt>目标提交</dt>
      <dd><code>{request.tag.targetOid.slice(0, 12)}</code></dd>
    </div>
  </dl>
{:else if request.mode === 'push'}
  <p class="tag-dialog-intro">
    {#if request.pushScope === 'single'}
      将单个本地标签 <code>{request.tag.name}</code>（对象 <code>{request.tag.objectOid.slice(0, 7)}</code>）按冻结 OID 推送至指定远端。
    {:else}
      将已确认的 {effectivePushCount} 个本地标签按冻结对象 OID 集合推送至指定远端（不会隐式强制覆盖远端已有不同标签）。
    {/if}
  </p>

  {#if request.pushScope === 'all' && readOnlyTags.length > 0}
    <div
      class="tag-alert tag-alert-warning"
      role="alert"
      data-testid="tag-push-all-readonly-blocked"
    >
      当前仓库包含 {readOnlyTags.length} 个非 UTF-8 只读不可写标签（如 <code>{readOnlyTags[0].name}</code>），无法执行全量推送，请对具体合法标签右键执行单标签推送。
    </div>
  {/if}

  <label class="tag-field">
    <span class="tag-field-label">目标远端</span>
    <select
      class="tag-select"
      data-testid="tag-push-remote-select"
      value={selectedRemoteName}
      disabled={isWriteBlocked || (remotes.length === 0 && selectedRemoteName.length === 0)}
      onchange={(event) => onRemoteSelectionChange(event.currentTarget.value)}
    >
      {#if remotes.length === 0 && selectedRemoteName.length === 0}
        <option value="">当前仓库尚未配置远端</option>
      {:else}
        {#if selectedRemote === null && selectedRemoteName.length > 0}
          <option value={selectedRemoteName} disabled>
            （原远端 {selectedRemoteName} 已失效，请重新选择）
          </option>
        {/if}
        {#each remotes as r (r.name)}
          <option value={r.name}>{r.name}</option>
        {/each}
      {/if}
    </select>
  </label>

  {#if pushDrift.drifted && pushDrift.reason}
    <div
      class="tag-alert tag-alert-warning"
      role="alert"
      data-testid="tag-push-drift-warning"
      data-drift-kind={pushDrift.kind}
    >
      <strong>推送目标已变化，请重新确认：</strong>
      <span>{pushDrift.reason}</span>
      {#if canReconfirmPushNow}
        <button
          type="button"
          class="tag-inline-cancel"
          data-testid="tag-push-reconfirm-btn"
          onclick={onReconfirmPushTarget}
        >
          重新确认最新推送目标
        </button>
      {/if}
    </div>
  {/if}

  {#if frozenPushBaseline !== null && frozenPushBaseline.resolutionOk && frozenPushBaseline.pushUrl}
    <dl class="tag-summary-box">
      <div class="tag-summary-row">
        <dt>冻结远端</dt>
        <dd data-testid="tag-push-frozen-remote">
          <code>{frozenPushBaseline.remoteName}</code>
        </dd>
      </div>
      <div class="tag-summary-row">
        <dt>推送地址</dt>
        <dd data-testid="tag-push-url-preview">
          <code>{frozenPushBaseline.pushUrl}</code>
        </dd>
      </div>
    </dl>
  {:else if pushTargetResolution.ok && pushTargetResolution.pushUrl}
    <dl class="tag-summary-box">
      <div class="tag-summary-row">
        <dt>推送地址</dt>
        <dd data-testid="tag-push-url-preview">
          <code>{pushTargetResolution.pushUrl}</code>
        </dd>
      </div>
    </dl>
  {:else if pushTargetResolution.reason && !pushDrift.drifted}
    <div
      class="tag-alert tag-alert-error"
      role="alert"
      data-testid="tag-push-remote-invalid"
    >
      {pushTargetResolution.reason}
    </div>
  {/if}

  {#if isNetworkSyncRunning}
    <div class="tag-alert tag-alert-info" data-testid="tag-push-progress">
      {syncAuthWaiting
        ? (syncAuthPromptHint ?? '正在等待系统凭据助手或 SSH 交互认证完成…')
        : (syncProgressMessage ?? '正在推送标签到远端…')}
    </div>
  {/if}

  {#if pushResult !== null}
    <div
      class={[
        'tag-alert',
        pushResult.outcome === 'all_succeeded' && !pushResult.refreshFailed
          ? 'tag-alert-success'
          : pushResult.outcome === 'failed' ||
              pushResult.outcome === 'rejected_or_failed'
            ? 'tag-alert-error'
            : 'tag-alert-warning',
      ]}
      data-testid="tag-push-result-banner"
      data-outcome={pushResult.outcome}
    >
      <strong>{pushResult.message}</strong>
      {#if pushResult.nextStep}
        <div class="tag-alert-next">{pushResult.nextStep}</div>
      {/if}
    </div>
    <TagPushResultList
      refResults={pushResult.refResults}
      summary={pushResult.summary}
      reconciledTargets={pushResult.reconciledTargets}
    />
  {/if}
{:else if request.mode === 'delete_remote'}
  <p class="tag-dialog-intro">
    远端删除标签采用严格两阶段确认：先只读查询远端标签对象 OID 与推送地址，核实无误后再执行条件删除（仅删除选定远端上的标签，不影响本地标签）。
  </p>

  <div class="tag-stage-row">
    <label class="tag-field tag-field-grow">
      <span class="tag-field-label">第一步：选择目标远端并查询远端真值</span>
      <select
        class="tag-select"
        data-testid="tag-delete-remote-select"
        value={selectedRemoteName}
        disabled={isBusyNow || (remotes.length === 0 && selectedRemoteName.length === 0)}
        onchange={(event) => onRemoteSelectionChange(event.currentTarget.value)}
      >
        {#if remotes.length === 0 && selectedRemoteName.length === 0}
          <option value="">当前仓库尚未配置远端</option>
        {:else}
          {#if selectedRemote === null && selectedRemoteName.length > 0}
            <option value={selectedRemoteName} disabled>
              （原远端 {selectedRemoteName} 已失效，请重新选择）
            </option>
          {/if}
          {#each remotes as r (r.name)}
            <option value={r.name}>{r.name}</option>
          {/each}
        {/if}
      </select>
    </label>
    <button
      type="button"
      class="tag-btn tag-btn-secondary"
      data-testid="tag-delete-remote-prepare-btn"
      disabled={isBusyNow || !pushTargetResolution.ok || !hasPrepareHandler}
      onclick={onPrepareRemoteDelete}
    >
      {prepareLoading
        ? '正在查询远端…'
        : isRemoteDeleteStage2Ready
          ? '重新查询远端'
          : '查询远端标签'}
    </button>
  </div>

  {#if !pushTargetResolution.ok && pushTargetResolution.reason}
    <div
      class="tag-alert tag-alert-error"
      role="alert"
      data-testid="tag-delete-remote-invalid-url"
    >
      {pushTargetResolution.reason}
    </div>
  {/if}

  {#if prepareLoading}
    <div class="tag-alert tag-alert-info" data-testid="tag-delete-remote-preparing">
      <span>正在只读查询远端 <code>{selectedRemote?.name}</code> 上的 <code>refs/tags/{request.tag.name}</code> 对象 OID…</span>
      <button
        type="button"
        class="tag-inline-cancel"
        data-testid="tag-delete-remote-cancel-prepare-btn"
        onclick={onCancelPrepare}
      >
        取消查询
      </button>
    </div>
  {/if}

  {#if prepareError}
    <div
      class="tag-alert tag-alert-error"
      role="alert"
      data-testid="tag-delete-remote-prepare-error"
    >
      {prepareError}
    </div>
  {/if}

  {#if prepareResult !== null && !remoteDeletePrepareValidity.valid && remoteDeletePrepareValidity.invalidatedReason}
    <div
      class="tag-alert tag-alert-warning"
      role="alert"
      data-testid="tag-delete-remote-prepare-invalidated"
    >
      <strong>原查询预览已失效：</strong>
      <span>{remoteDeletePrepareValidity.invalidatedReason}</span>
    </div>
  {/if}

  {#if isRemoteDeleteStage2Ready && prepareResult !== null}
    {#if !prepareResult.existsOnRemote || !prepareResult.remoteObjectOid}
      <div
        class="tag-alert tag-alert-warning"
        data-testid="tag-delete-remote-not-found"
      >
        <strong>远端不存在该标签：</strong>
        远端 <code>{prepareResult.remoteName}</code>（<code>{prepareResult.displayPushUrl}</code>）上当前不存在 <code>{prepareResult.remoteRef}</code>，无需删除。
      </div>
    {:else}
      <div
        class="tag-alert tag-alert-warning"
        data-testid="tag-delete-remote-stage2-confirm"
      >
        <strong>第二步：高危二次确认</strong>
        确认后将按锁定的远端对象 OID 条件删除远端标签（若远端已被他人改写则自动拒绝，绝不误删）。
      </div>

      <dl class="tag-summary-box" data-testid="tag-delete-remote-preview">
        <div class="tag-summary-row">
          <dt>目标远端</dt>
          <dd data-testid="tag-delete-remote-preview-remote">
            <code>{prepareResult.remoteName}</code>
          </dd>
        </div>
        <div class="tag-summary-row">
          <dt>推送地址</dt>
          <dd data-testid="tag-delete-remote-preview-url">
            <code>{prepareResult.displayPushUrl}</code>
          </dd>
        </div>
        <div class="tag-summary-row">
          <dt>远端引用</dt>
          <dd><code>{prepareResult.remoteRef}</code></dd>
        </div>
        <div class="tag-summary-row">
          <dt>远端标签 OID</dt>
          <dd data-testid="tag-delete-remote-preview-oid">
            <code>{prepareResult.remoteObjectOid.slice(0, 12)}</code>
            <span class="tag-full-oid">{prepareResult.remoteObjectOid}</span>
          </dd>
        </div>
        {#if prepareResult.peeledTargetOid}
          <div class="tag-summary-row">
            <dt>解引用目标</dt>
            <dd>
              <code>{prepareResult.peeledTargetOid.slice(0, 12)}</code>
              {#if prepareResult.targetType}
                <span>（{prepareResult.targetType}）</span>
              {/if}
            </dd>
          </div>
        {/if}
      </dl>
    {/if}
  {/if}

  {#if isNetworkSyncRunning}
    <div class="tag-alert tag-alert-info" data-testid="tag-delete-remote-progress">
      {syncAuthWaiting
        ? (syncAuthPromptHint ?? '正在等待系统凭据助手或 SSH 交互认证完成…')
        : (syncProgressMessage ?? '正在从远端删除标签…')}
    </div>
  {/if}

  {#if deleteRemoteResult !== null}
    <div
      class={[
        'tag-alert',
        deleteRemoteResult.outcome === 'deleted' && !deleteRemoteResult.refreshFailed
          ? 'tag-alert-success'
          : deleteRemoteResult.outcome === 'failed'
            ? 'tag-alert-error'
            : 'tag-alert-warning',
      ]}
      data-testid="tag-delete-remote-result"
      data-outcome={deleteRemoteResult.outcome}
    >
      <strong>{deleteRemoteResult.message}</strong>
      {#if deleteRemoteResult.nextStep}
        <div class="tag-alert-next">{deleteRemoteResult.nextStep}</div>
      {/if}
    </div>
  {/if}
{/if}

<style>
  .tag-dialog-intro {
    margin: 0;
    font-size: var(--font-size-xs);
    color: var(--text-secondary);
    line-height: var(--line-height-base);
  }

  .tag-stage-row {
    display: flex;
    align-items: flex-end;
    gap: var(--space-2);
  }

  .tag-field {
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
    font-size: var(--font-size-xs);
  }

  .tag-field-grow {
    flex: 1;
    min-width: 0;
  }

  .tag-field-label {
    color: var(--text-secondary);
    font-weight: 600;
  }

  .tag-select {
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

  .tag-select:focus-visible,
  .tag-btn:focus-visible,
  .tag-inline-cancel:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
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

  .tag-alert {
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
    padding: var(--space-2);
    border: var(--space-hairline) solid transparent;
    border-radius: var(--radius-sm);
    font-size: var(--font-size-xs);
    line-height: var(--line-height-base);
  }

  .tag-alert-info {
    background: var(--branch-notice-info-bg);
    border-color: var(--branch-notice-info-border);
    color: var(--branch-notice-info-text);
  }

  .tag-alert-success {
    background: var(--branch-notice-success-bg);
    border-color: var(--branch-notice-success-border);
    color: var(--branch-notice-success-text);
  }

  .tag-alert-warning {
    background: var(--branch-notice-warning-bg);
    border-color: var(--branch-notice-warning-border);
    color: var(--branch-notice-warning-text);
  }

  .tag-alert-error {
    background: var(--branch-notice-error-bg);
    border-color: var(--branch-notice-error-border);
    color: var(--branch-notice-error-text);
  }

  .tag-alert-next {
    font-size: var(--font-size-xs);
    opacity: 0.92;
  }

  .tag-inline-cancel {
    align-self: flex-start;
    padding: var(--space-half) var(--space-2);
    border: var(--space-hairline) solid currentColor;
    border-radius: var(--radius-sm);
    background: transparent;
    color: inherit;
    font-size: var(--font-size-xs);
    cursor: pointer;
  }

  .tag-btn {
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

  .tag-btn-secondary {
    padding: var(--space-1-5) var(--space-2);
    font-size: var(--font-size-xs);
  }

  .tag-btn:hover:not(:disabled) {
    background: var(--bg-surface-hover);
    border-color: var(--border-strong);
  }

  .tag-btn:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }
</style>
