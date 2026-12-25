<script lang="ts">
  // 单仓身份状态与局部失败汇总横幅：呈现工作树共享提示、恢复重扫、StaleState、错误汇总与保存成功反馈
  import type { CommandError } from '$lib/ipc';
  import type {
    RepoIdentitySnapshot,
    RepoIdentityUpdateResponse,
  } from '$lib/ipc_m11';
  import type { RepoIdentityActiveAlert } from './repoIdentityModel';

  interface RepoIdentityStatusBannersProps {
    snapshot: RepoIdentitySnapshot | null;
    isMainWorktreeSharingConfig: boolean;
    needsRecovery: boolean;
    postWriteRecoveryHint: string | null;
    uncertainFieldKeys: readonly string[];
    isStale: boolean;
    staleMessage: string | null;
    saveError: CommandError | null;
    activeAlert: RepoIdentityActiveAlert | null;
    lastResponse: RepoIdentityUpdateResponse | null;
    isLoading: boolean;
    isSaving: boolean;
    onReload: () => void;
  }

  let {
    snapshot,
    isMainWorktreeSharingConfig,
    needsRecovery,
    postWriteRecoveryHint,
    uncertainFieldKeys,
    isStale,
    staleMessage,
    saveError,
    activeAlert,
    lastResponse,
    isLoading,
    isSaving,
    onReload,
  }: RepoIdentityStatusBannersProps = $props();
</script>

{#if snapshot !== null && snapshot.sharesGitDir}
  <div
    class="banner banner-warning"
    role="note"
    data-testid="repo-identity-shared-notice"
    data-common-git-dir={snapshot.commonGitDirPath}
    data-share-role={isMainWorktreeSharingConfig ? 'main-worktree' : 'linked-worktree'}
  >
    <strong class="banner-title">
      {isMainWorktreeSharingConfig
        ? '主工作树共享配置提示'
        : 'Linked Worktree 共享配置提示'}
    </strong>
    <p class="banner-text">
      {isMainWorktreeSharingConfig
        ? '当前主工作树已关联其他 linked worktree，修改公共 Git 目录中的本地身份配置将同时影响所有关联工作树：'
        : '当前配置保存在公共 Git 目录，与主工作树及同组所有 linked worktree 共享；修改本地身份将同时影响该组工作树：'}
    </p>
    <code class="path-truncate" title={snapshot.commonGitDirPath}>
      {snapshot.commonGitDirPath}
    </code>
  </div>
{/if}

{#if needsRecovery}
  <div
    class="banner banner-warning stale-banner"
    role="alert"
    data-testid="repo-identity-recovery-banner"
  >
    <div class="stale-banner-body">
      <strong class="banner-title">仓库需要恢复重扫（写后状态不确定）</strong>
      <p class="banner-text">
        {postWriteRecoveryHint ??
          '写后回读或仓库重扫未完成，继续保存已被阻断；请先执行仓库恢复重扫并重新读取身份配置。'}
        {#if uncertainFieldKeys.length > 0}
          （不确定字段：{uncertainFieldKeys.join('、')}）
        {/if}
      </p>
    </div>
    <button
      type="button"
      class="btn btn-primary btn-compact"
      data-testid="repo-identity-recover-btn"
      disabled={isLoading || isSaving}
      onclick={onReload}
    >
      {isLoading ? '恢复中...' : '恢复并重新加载'}
    </button>
  </div>
{:else if postWriteRecoveryHint !== null && saveError === null}
  <p class="banner banner-warning" role="status" data-testid="repo-identity-recovery-hint">
    {postWriteRecoveryHint}
  </p>
{/if}

{#if isStale}
  <div
    class="banner banner-warning stale-banner"
    role="alert"
    data-testid="repo-identity-stale-banner"
  >
    <div class="stale-banner-body">
      <strong class="banner-title">配置版本已过期（StaleState）</strong>
      <p class="banner-text">
        {staleMessage ??
          '本地 Git 配置已在外部发生变更，请先重新加载最新快照后再重新应用修改。'}
      </p>
    </div>
    <button
      type="button"
      class="btn btn-primary btn-compact"
      data-testid="repo-identity-reload-btn"
      disabled={isLoading || isSaving}
      onclick={onReload}
    >
      重新加载
    </button>
  </div>
{/if}

{#if activeAlert !== null}
  <p
    class="banner banner-error"
    role="alert"
    data-testid="repo-identity-error"
    data-error-code={activeAlert.code}
  >
    {activeAlert.message}
  </p>
{/if}

{#if lastResponse !== null && lastResponse.allSucceeded && !isStale && activeAlert === null}
  <p
    class="banner banner-success"
    role="status"
    data-testid="repo-identity-success"
  >
    单仓身份配置已保存，并已按仓库最新本地配置回读刷新。
  </p>
{/if}

<style>
  .banner {
    margin: 0;
    padding: var(--space-2) var(--space-3);
    border-radius: var(--radius-sm);
    font-size: var(--font-size-sm);
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
  }

  .banner-warning {
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
  }

  .banner-error {
    background: var(--status-error-bg);
    color: var(--status-error-text);
  }

  .banner-success {
    background: var(--status-success-bg);
    color: var(--status-success-text);
  }

  .banner-title {
    font-size: var(--font-size-sm);
    font-weight: 600;
  }

  .banner-text {
    margin: 0;
    font-size: var(--font-size-xs);
  }

  .stale-banner {
    flex-direction: row;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
  }

  .stale-banner-body {
    display: flex;
    flex-direction: column;
    gap: var(--space-half);
    min-width: 0;
  }

  .path-truncate {
    display: block;
    max-width: 100%;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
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

  .btn-primary {
    background: var(--accent-primary);
    border-color: var(--accent-primary);
    color: var(--accent-contrast);
  }
</style>
