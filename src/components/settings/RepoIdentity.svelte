<script module lang="ts">
  // 纯逻辑已按职责拆分至同级 .ts 模块，此处保留原具名导出与模块作用域绑定
  import * as __mod_repoIdentityModel from './repoIdentityModel';
  import type { RepoIdentityProps, IdentityPostWriteErrorPayload } from './repoIdentityModel';
  import { repoGetIdentity, repoSetIdentity } from '$lib/ipc_m11';

  export const hasWorktreeOverrideForStringField = __mod_repoIdentityModel.hasWorktreeOverrideForStringField;
  export const hasWorktreeOverrideForGpgSignField = __mod_repoIdentityModel.hasWorktreeOverrideForGpgSignField;
  export const extractPostWriteErrorPayload = __mod_repoIdentityModel.extractPostWriteErrorPayload;
  export const nextRepoIdentityInstancePrefix = __mod_repoIdentityModel.nextRepoIdentityInstancePrefix;
  export const formatIdentityOriginLabel = __mod_repoIdentityModel.formatIdentityOriginLabel;
  export const formatIdentityOriginDescription = __mod_repoIdentityModel.formatIdentityOriginDescription;
  export const formatGpgSignSettingLabel = __mod_repoIdentityModel.formatGpgSignSettingLabel;
  export const formatGpgSignEffectiveLabel = __mod_repoIdentityModel.formatGpgSignEffectiveLabel;
  export const formatPatchOpLabel = __mod_repoIdentityModel.formatPatchOpLabel;
  export const isRepoIdentityPatchOpValue = __mod_repoIdentityModel.isRepoIdentityPatchOpValue;
  export const isGpgSignSettingValue = __mod_repoIdentityModel.isGpgSignSettingValue;
  export const buildStringFieldPatch = __mod_repoIdentityModel.buildStringFieldPatch;
  export const buildGpgSignFieldPatch = __mod_repoIdentityModel.buildGpgSignFieldPatch;
  export const formatRepoIdentityValidationMessage = __mod_repoIdentityModel.formatRepoIdentityValidationMessage;
  export const defaultGenerateRepoIdentityOperationId = __mod_repoIdentityModel.defaultGenerateRepoIdentityOperationId;
  export type { RepoIdentityProps, IdentityPostWriteErrorPayload };
</script>

<script lang="ts">
  // 单仓身份设置面板壳：组装生命周期控制器、状态反馈横幅与三项字段编辑卡片，仅通过冻结接口读写当前仓库的 user.name、user.email 与 commit.gpgSign
  import { untrack } from 'svelte';
  import RepoIdentityFieldCard from './RepoIdentityFieldCard.svelte';
  import RepoIdentityStatusBanners from './RepoIdentityStatusBanners.svelte';
  import { createRepoIdentityLifecycleController } from './repoIdentityLifecycle.svelte';

  let {
    repoId,
    repoLabel = null,
    onClose,
    onSaved,
    onSavingChange = undefined,
    getIdentity = repoGetIdentity,
    setIdentity = repoSetIdentity,
    generateOperationId = defaultGenerateRepoIdentityOperationId,
    recoverRepo = undefined,
  }: RepoIdentityProps = $props();

  const idPrefix = nextRepoIdentityInstancePrefix();

  const userNameModeId = `${idPrefix}-userName-mode`;
  const userNameInputId = `${idPrefix}-userName-input`;
  const userEmailModeId = `${idPrefix}-userEmail-mode`;
  const userEmailInputId = `${idPrefix}-userEmail-input`;
  const gpgSignModeId = `${idPrefix}-gpgSign-mode`;
  const gpgSignSelectId = `${idPrefix}-gpgSign-select`;

  const lifecycle = createRepoIdentityLifecycleController({
    getRepoId: () => repoId,
    getIdentityFn: () => getIdentity,
    setIdentityFn: () => setIdentity,
    getGenerateOperationId: () => generateOperationId,
    getRecoverRepo: () => recoverRepo,
    getOnClose: () => onClose,
    getOnSaved: () => onSaved,
  });

  // 组件卸载时递增全部代次令牌，阻断迟到响应写回，并通知主壳释放保存中保护态
  $effect(() => {
    lifecycle.activate();
    return () => {
      lifecycle.dispose();
      onSavingChange?.(false);
    };
  });

  // 实时向主壳同步当前是否处于在途保存状态，避免保存中途切页或关闭设置抽屉丢失逐项结果
  $effect(() => {
    const savingNow = lifecycle.isSaving;
    onSavingChange?.(savingNow);
  });

  // 监听活跃 repoId 变化：立即递增代次、丢弃旧仓未保存编辑与旧结果，并重新拉取新仓身份
  $effect(() => {
    const currentRepoId = lifecycle.normalizedRepoId;
    untrack(() => {
      lifecycle.syncRepoId(currentRepoId);
    });
  });

  function handleFormSubmit(event: SubmitEvent): void {
    event.preventDefault();
    void lifecycle.handleSave();
  }
</script>

<section
  class="settings-panel"
  data-testid="repo-identity-panel"
  data-repo-id={lifecycle.normalizedRepoId ?? ''}
  data-dirty={lifecycle.draft.hasPendingChanges ? 'true' : 'false'}
  data-loading={lifecycle.isLoading ? 'true' : 'false'}
  data-saving={lifecycle.isSaving ? 'true' : 'false'}
  data-stale={lifecycle.isStale ? 'true' : 'false'}
  data-needs-recovery={lifecycle.needsRecovery ? 'true' : 'false'}
  aria-label="单仓 Git 身份设置"
>
  <header class="panel-header">
    <div class="panel-header-row">
      <div class="panel-header-text">
        <h2 class="panel-title">仓库身份设置 (Repository Identity)</h2>
        {#if lifecycle.normalizedRepoId !== null}
          <p class="panel-repo-label" title={repoLabel ?? lifecycle.normalizedRepoId}>
            当前仓库：{repoLabel && repoLabel.trim().length > 0 ? repoLabel : lifecycle.normalizedRepoId}
          </p>
        {/if}
      </div>

      {#if lifecycle.normalizedRepoId !== null && !lifecycle.isStale && !lifecycle.needsRecovery}
        <button
          type="button"
          class="btn btn-secondary btn-compact"
          data-testid="repo-identity-reload-btn"
          disabled={lifecycle.isLoading || lifecycle.isSaving}
          onclick={() => void lifecycle.handleReload()}
        >
          {lifecycle.isLoading ? '加载中...' : '重新加载'}
        </button>
      {/if}
    </div>

    <p class="panel-subtitle">
      仅通过标准 <code>git config --local</code> 管理当前仓库的 <code>user.name</code>、<code>user.email</code>
      与 <code>commit.gpgSign</code>，绝不修改全局配置或在工作区写入私有文件。
    </p>
  </header>

  {#if lifecycle.normalizedRepoId === null}
    <div class="empty-state" data-testid="repo-identity-empty" role="status">
      当前未打开仓库，请先打开仓库后再配置单仓身份。
    </div>
  {:else}
    <RepoIdentityStatusBanners
      snapshot={lifecycle.snapshot}
      isMainWorktreeSharingConfig={lifecycle.isMainWorktreeSharingConfig}
      needsRecovery={lifecycle.needsRecovery}
      postWriteRecoveryHint={lifecycle.postWriteRecoveryHint}
      uncertainFieldKeys={lifecycle.uncertainFieldKeys}
      isStale={lifecycle.isStale}
      staleMessage={lifecycle.staleMessage}
      saveError={lifecycle.saveError}
      activeAlert={lifecycle.activeAlert}
      lastResponse={lifecycle.lastResponse}
      isLoading={lifecycle.isLoading}
      isSaving={lifecycle.isSaving}
      onReload={() => void lifecycle.handleReload()}
    />

    {#if lifecycle.isLoading && lifecycle.snapshot === null}
      <div class="empty-state" data-testid="repo-identity-loading" role="status">
        正在读取当前仓库的身份配置...
      </div>
    {:else if lifecycle.snapshot !== null}
      <form
        class="settings-form"
        data-testid="repo-identity-form"
        novalidate
        onsubmit={handleFormSubmit}
      >
        <RepoIdentityFieldCard
          kind="string"
          field="userName"
          gitConfigKey="user.name"
          labelText="作者姓名"
          snapshotField={lifecycle.snapshot.userName}
          hasWorktreeOverride={lifecycle.userNameHasWorktreeOverride}
          modeId={userNameModeId}
          controlId={userNameInputId}
          mode={lifecycle.draft.userNameMode}
          value={lifecycle.draft.userNameInput}
          disabled={lifecycle.controlsDisabled}
          result={lifecycle.userNameResult}
          onModeChange={lifecycle.draft.handleUserNameModeChange}
          onValueChange={lifecycle.draft.handleUserNameInput}
        />

        <RepoIdentityFieldCard
          kind="string"
          field="userEmail"
          gitConfigKey="user.email"
          labelText="作者邮箱"
          inputModeAttr="email"
          snapshotField={lifecycle.snapshot.userEmail}
          hasWorktreeOverride={lifecycle.userEmailHasWorktreeOverride}
          modeId={userEmailModeId}
          controlId={userEmailInputId}
          mode={lifecycle.draft.userEmailMode}
          value={lifecycle.draft.userEmailInput}
          disabled={lifecycle.controlsDisabled}
          result={lifecycle.userEmailResult}
          onModeChange={lifecycle.draft.handleUserEmailModeChange}
          onValueChange={lifecycle.draft.handleUserEmailInput}
        />

        <RepoIdentityFieldCard
          kind="gpgSign"
          field="gpgSign"
          gitConfigKey="commit.gpgSign"
          labelText="提交签名开关"
          snapshotField={lifecycle.snapshot.gpgSign}
          hasWorktreeOverride={lifecycle.gpgSignHasWorktreeOverride}
          modeId={gpgSignModeId}
          controlId={gpgSignSelectId}
          mode={lifecycle.draft.gpgSignMode}
          value={lifecycle.draft.gpgSignInput}
          disabled={lifecycle.controlsDisabled}
          result={lifecycle.gpgSignResult}
          onModeChange={lifecycle.draft.handleGpgSignModeChange}
          onValueChange={lifecycle.draft.handleGpgSignSelectChange}
        />

        <div class="form-actions">
          <span class="pending-summary" data-testid="repo-identity-pending-summary">
            {#if lifecycle.isSaving}
              正在保存本地配置...
            {:else if lifecycle.draft.hasPendingChanges}
              已选择 {lifecycle.draft.pendingChangeCount} 项待保存更改
            {:else}
              当前没有待保存的更改
            {/if}
          </span>

          <div class="action-buttons">
            <button
              type="button"
              class="btn btn-secondary"
              data-testid="repo-identity-cancel-btn"
              disabled={lifecycle.isSaving}
              onclick={lifecycle.handleCancel}
            >
              {lifecycle.draft.hasAnyUnsavedDraft ? '放弃编辑' : onClose ? '关闭' : '取消'}
            </button>
            <button
              type="button"
              class="btn btn-primary"
              data-testid="repo-identity-save-btn"
              disabled={!lifecycle.canSave}
              onclick={() => void lifecycle.handleSave()}
            >
              {lifecycle.isSaving ? '保存中...' : '保存更改'}
            </button>
          </div>
        </div>
      </form>
    {/if}
  {/if}
</section>

<style>
  .settings-panel {
    display: flex;
    flex-direction: column;
    gap: var(--space-3);
    padding: var(--space-3);
    background: var(--bg-panel);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-md);
    line-height: var(--line-height-base);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-md);
  }

  .panel-header {
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
    padding-bottom: var(--space-2);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
  }

  .panel-header-row {
    display: flex;
    align-items: flex-start;
    justify-content: space-between;
    gap: var(--space-2);
  }

  .panel-header-text {
    display: flex;
    flex-direction: column;
    gap: var(--space-half);
    min-width: 0;
  }

  .panel-title {
    margin: 0;
    font-size: var(--font-size-md);
    font-weight: 600;
    color: var(--text-primary);
  }

  .panel-repo-label {
    margin: 0;
    font-size: var(--font-size-xs);
    color: var(--text-secondary);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .panel-subtitle {
    margin: 0;
    font-size: var(--font-size-sm);
    color: var(--text-secondary);
  }

  .panel-subtitle code {
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
  }

  .empty-state {
    padding: var(--space-3);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    border: var(--space-hairline) solid var(--border-subtle);
    color: var(--text-secondary);
    font-size: var(--font-size-sm);
  }

  .settings-form {
    display: flex;
    flex-direction: column;
    gap: var(--space-3);
  }

  .form-actions {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    padding-top: var(--space-2);
    border-top: var(--space-hairline) solid var(--border-subtle);
  }

  .pending-summary {
    font-size: var(--font-size-xs);
    color: var(--text-secondary);
  }

  .action-buttons {
    display: inline-flex;
    align-items: center;
    gap: var(--space-2);
  }

  .btn {
    padding: var(--space-1) var(--space-3);
    border-radius: var(--radius-sm);
    border: var(--space-hairline) solid var(--border-subtle);
    font-family: var(--font-sans);
    font-size: var(--font-size-sm);
    cursor: pointer;
    white-space: nowrap;
  }

  .btn-compact {
    padding: var(--space-1) var(--space-2);
    font-size: var(--font-size-xs);
  }

  .btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .btn:disabled {
    opacity: 0.5;
    cursor: not-allowed;
  }

  .btn-secondary {
    background: var(--bg-surface);
    color: var(--text-primary);
  }

  .btn-secondary:hover:not(:disabled) {
    background: var(--bg-surface-hover);
  }

  .btn-primary {
    background: var(--accent-primary);
    border-color: var(--accent-primary);
    color: var(--accent-contrast);
  }
</style>
