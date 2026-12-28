<script lang="ts">
  // 克隆参数表单子组件：覆盖远程地址、目标目录（保留尾随空格、禁止覆盖提示）、书签分组、分支与认证模式选择
  import type { BookmarkFolder, SyncAuthMode } from '$lib/ipc_m11';
  import { redactCloneText } from './CloneDialog.logic';

  interface CloneDialogFormProps {
    remoteUrl: string;
    targetPath: string;
    branch: string;
    authMode: SyncAuthMode;
    isolatedMode?: boolean;
    isolationStatePending?: boolean;
    isolationStateFailed?: boolean;
    isolationErrorMessage?: string | null;
    onRetryIsolationCheck?: () => void | Promise<unknown>;
    selectedFolderId: string;
    sortedFolders: readonly BookmarkFolder[];
    showFolderSelector: boolean;
    isRunning: boolean;
    browsingDirectory?: boolean;
    remoteUrlInputId: string;
    targetPathInputId: string;
    folderSelectId: string;
    branchInputId: string;
    authModeSelectId: string;
    onRemoteUrlInput: (value: string) => void;
    onTargetPathInput: (value: string) => void;
    onBrowseTargetDirectory?: () => void;
    onSelectedFolderChange: (value: string) => void;
    onBranchInput: (value: string) => void;
    onAuthModeChange: (value: string) => void;
    onRemoteUrlInputMount: (el: HTMLInputElement | null) => void;
    onSubmit: () => void;
    onClose: () => void;
  }

  let {
    remoteUrl,
    targetPath,
    branch,
    authMode,
    isolatedMode = false,
    isolationStatePending = false,
    isolationStateFailed = false,
    isolationErrorMessage = null,
    onRetryIsolationCheck = undefined,
    selectedFolderId,
    sortedFolders,
    showFolderSelector,
    isRunning,
    browsingDirectory = false,
    remoteUrlInputId,
    targetPathInputId,
    folderSelectId,
    branchInputId,
    authModeSelectId,
    onRemoteUrlInput,
    onTargetPathInput,
    onBrowseTargetDirectory = undefined,
    onSelectedFolderChange,
    onBranchInput,
    onAuthModeChange,
    onRemoteUrlInputMount,
    onSubmit,
    onClose,
  }: CloneDialogFormProps = $props();

  const isolationBlocked = $derived<boolean>(
    isolationStatePending || isolationStateFailed,
  );
  const safeIsolationErrorDetail = $derived<string | null>(
    isolationErrorMessage !== null && isolationErrorMessage.trim().length > 0
      ? redactCloneText(isolationErrorMessage.trim())
      : null,
  );

  function handleFormSubmit(event: SubmitEvent): void {
    event.preventDefault();
    onSubmit();
  }

  function handleSubmitButtonClick(event: MouseEvent): void {
    event.preventDefault();
    onSubmit();
  }
</script>

<form class="clone-dialog-form" onsubmit={handleFormSubmit}>
  <div class="clone-field">
    <label class="clone-label" for={remoteUrlInputId}>远程地址</label>
    <!-- 远程地址输入框严禁设 title tooltip，避免悬停暴露原始含凭据 URL（D-R1-P1-06） -->
    <input
      id={remoteUrlInputId}
      type="text"
      class="clone-input clone-input-mono"
      data-testid="clone-remote-url-input"
      placeholder="https://github.com/org/repo.git、git@host:org/repo.git 或本地路径"
      value={remoteUrl}
      disabled={isRunning}
      {@attach (node) => {
        onRemoteUrlInputMount(node);
        return () => {
          onRemoteUrlInputMount(null);
        };
      }}
      oninput={(event) => onRemoteUrlInput(event.currentTarget.value)}
    />
  </div>

  <div class="clone-field">
    <label class="clone-label" for={targetPathInputId}>目标目录路径</label>
    <div class="clone-path-row">
      <input
        id={targetPathInputId}
        type="text"
        class="clone-input clone-input-mono"
        data-testid="clone-target-path-input"
        placeholder="/Users/dev/projects/my-repo"
        value={targetPath}
        title={targetPath}
        disabled={isRunning}
        oninput={(event) => onTargetPathInput(event.currentTarget.value)}
      />
      {#if onBrowseTargetDirectory}
        <button
          type="button"
          class="clone-btn clone-browse-btn"
          data-testid="clone-target-browse-btn"
          title="浏览并选择存放克隆仓库的父目录（将自动拼接仓库名）"
          disabled={isRunning || browsingDirectory}
          onclick={onBrowseTargetDirectory}
        >
          {browsingDirectory ? '选择中…' : '浏览…'}
        </button>
      {/if}
    </div>
    <span class="clone-field-hint">
      点击「浏览…」选择父目录后将按远程地址自动拼接新仓库目录名；目标路径必须尚不存在，绝不覆盖已有目录或文件。
    </span>
  </div>

  {#if showFolderSelector}
    <div class="clone-field">
      <label class="clone-label" for={folderSelectId}>归属书签分组（可选）</label>
      <select
        id={folderSelectId}
        class="clone-select"
        data-testid="clone-folder-select"
        value={selectedFolderId}
        disabled={isRunning}
        onchange={(event) => onSelectedFolderChange(event.currentTarget.value)}
      >
        <option value="">不加入分组（仅记录最近仓库）</option>
        {#each sortedFolders as folder (folder.id)}
          <option value={folder.id} selected={selectedFolderId === folder.id}>
            {folder.name}
          </option>
        {/each}
        {#if selectedFolderId.length > 0 && !sortedFolders.some((f) => f.id === selectedFolderId)}
          <option value={selectedFolderId} selected={true}>
            指定分组（{selectedFolderId}）
          </option>
        {/if}
      </select>
    </div>
  {/if}

  <div class="clone-field-grid">
    <div class="clone-field">
      <label class="clone-label" for={branchInputId}>分支（可选）</label>
      <input
        id={branchInputId}
        type="text"
        class="clone-input clone-input-mono"
        data-testid="clone-branch-input"
        placeholder="留空则使用远端默认分支"
        value={branch}
        disabled={isRunning}
        oninput={(event) => onBranchInput(event.currentTarget.value)}
      />
    </div>

    <div class="clone-field">
      <label class="clone-label" for={authModeSelectId}>认证模式</label>
      <select
        id={authModeSelectId}
        class="clone-select"
        data-testid="clone-auth-mode-select"
        data-isolation-pending={isolationStatePending ? 'true' : 'false'}
        data-isolation-failed={isolationStateFailed ? 'true' : 'false'}
        value={isolatedMode ? 'nonInteractive' : authMode}
        disabled={isRunning || isolationBlocked}
        onchange={(event) => onAuthModeChange(event.currentTarget.value)}
      >
        <option
          value="foregroundInteractive"
          disabled={isolatedMode || isolationBlocked}
          selected={!isolatedMode && authMode === 'foregroundInteractive'}
        >
          前台交互认证（允许凭据与 SSH 提示）
        </option>
        <option
          value="nonInteractive"
          selected={isolatedMode || authMode === 'nonInteractive'}
        >
          非交互认证（禁用认证提示）
        </option>
      </select>
      {#if isolationStatePending}
        <span
          class="clone-field-hint clone-isolation-hint"
          data-testid="clone-isolation-pending-hint"
          role="status"
        >
          正在检测运行环境隔离状态，请等待环境初始化完成后再选择认证模式或开始克隆
        </span>
      {:else if isolationStateFailed}
        <div
          class="clone-isolation-failed-box"
          data-testid="clone-isolation-failed-hint"
          role="alert"
        >
          <span class="clone-field-hint clone-isolation-error-text">
            {safeIsolationErrorDetail !== null
              ? `运行环境初始化失败，无法确认隔离认证策略，已保持禁用前台交互认证与克隆提交（${safeIsolationErrorDetail}）。`
              : '运行环境初始化失败，无法确认隔离认证策略，已保持禁用前台交互认证与克隆提交。'}
          </span>
          {#if onRetryIsolationCheck !== undefined}
            <button
              type="button"
              class="clone-btn clone-isolation-retry-btn"
              data-testid="clone-isolation-retry-btn"
              onclick={() => void onRetryIsolationCheck?.()}
            >
              重试环境检测
            </button>
          {/if}
        </div>
      {:else if isolatedMode}
        <span
          class="clone-field-hint clone-isolation-hint"
          data-testid="clone-isolated-auth-hint"
          role="note"
        >
          隔离验收环境已禁用交互认证，已自动使用非交互模式
        </span>
      {/if}
    </div>
  </div>

  <footer class="clone-dialog-footer">
    <button
      type="button"
      class="clone-btn"
      data-testid="clone-close-btn"
      onclick={onClose}
    >
      取消
    </button>
    <button
      type="submit"
      class="clone-btn clone-btn-primary"
      data-testid="clone-submit-btn"
      disabled={isRunning || isolationBlocked}
      onclick={handleSubmitButtonClick}
    >
      {isolationStatePending
        ? '等待环境就绪…'
        : isolationStateFailed
          ? '环境初始化失败'
          : '开始克隆'}
    </button>
  </footer>
</form>

<style>
  .clone-dialog-form {
    display: flex;
    flex-direction: column;
    gap: var(--space-3);
  }

  .clone-field-grid {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(13rem, 1fr));
    gap: var(--space-2);
  }

  .clone-field {
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
    min-width: 0;
  }

  .clone-path-row {
    display: flex;
    align-items: center;
    gap: var(--space-1);
    min-width: 0;
  }

  .clone-path-row .clone-input {
    flex: 1;
    min-width: 0;
  }

  .clone-browse-btn {
    flex-shrink: 0;
  }

  .clone-label {
    font-size: var(--font-size-xs);
    font-weight: 500;
    color: var(--text-secondary);
  }

  .clone-field-hint {
    font-size: var(--font-size-xs);
    color: var(--text-muted);
  }

  .clone-isolation-hint {
    color: var(--status-warning-text);
  }

  .clone-isolation-failed-box {
    display: flex;
    flex-direction: column;
    align-items: flex-start;
    gap: var(--space-1);
    padding: var(--space-1) var(--space-2);
    border-radius: var(--radius-sm);
    background: var(--status-error-bg);
  }

  .clone-isolation-error-text {
    color: var(--status-error-text);
  }

  .clone-isolation-retry-btn {
    padding: var(--space-half) var(--space-2);
  }

  .clone-input,
  .clone-select {
    width: 100%;
    box-sizing: border-box;
    padding: var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-input);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
  }

  .clone-input-mono {
    font-family: var(--font-mono);
    overflow: hidden;
    text-overflow: ellipsis;
  }

  .clone-input:focus,
  .clone-select:focus {
    outline: none;
    border-color: var(--accent-primary);
    box-shadow: var(--focus-ring);
  }

  .clone-input:disabled,
  .clone-select:disabled {
    opacity: 0.6;
    cursor: not-allowed;
  }

  .clone-dialog-footer {
    display: flex;
    align-items: center;
    justify-content: flex-end;
    gap: var(--space-2);
    padding-top: var(--space-2);
    border-top: var(--space-hairline) solid var(--border-subtle);
  }

  .clone-btn {
    padding: var(--space-1) var(--space-3);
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

  .clone-btn:hover:not(:disabled) {
    background: var(--bg-surface-hover);
  }

  .clone-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .clone-btn:disabled {
    opacity: 0.5;
    cursor: not-allowed;
  }

  .clone-btn-primary {
    background: var(--accent-primary);
    border-color: var(--accent-primary);
    color: var(--accent-contrast);
  }

  .clone-btn-primary:hover:not(:disabled) {
    background: var(--accent-primary);
    opacity: 0.92;
  }
</style>
