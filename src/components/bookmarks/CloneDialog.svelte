<script module lang="ts">
  import type { BookmarkFolder } from '$lib/ipc_m11';
  import {
    redactCloneText,
    sanitizeCloneError,
    isExistingTargetPathError,
    isExistingNonEmptyDirError,
    formatCloneError,
    deriveRepoNameFromRemoteUrl,
    buildAutoTargetPath,
    validateCloneFormInput,
    captureRestoreFocusTarget,
    defaultGenerateOperationId,
    type CloneDialogResult,
    type CloneDialogCloseWaitResult,
    type CloneDialogCloseCoordinator,
    type CloneDialogChannelLike,
    type CloneDialogProps,
    type CloneDialogStatus,
    type CloneDialogFocusableTarget,
  } from './CloneDialog.logic';
  export {
    redactCloneText, sanitizeCloneError, isExistingTargetPathError,
    isExistingNonEmptyDirError, formatCloneError, deriveRepoNameFromRemoteUrl,
    buildAutoTargetPath, validateCloneFormInput, captureRestoreFocusTarget,
    defaultGenerateOperationId, type CloneDialogResult, type CloneDialogCloseWaitResult,
    type CloneDialogCloseCoordinator, type CloneDialogChannelLike, type CloneDialogProps,
    type CloneDialogStatus, type CloneDialogFocusableTarget,
  };
</script>

<script lang="ts">
  // 仓库克隆对话框壳层：协调弹窗生命周期、焦点恢复、Escape 拦截与原生窗口关闭协调器，并将表单与进度视图委托给子组件
  import { untrack } from 'svelte';
  import { pickDirectoryDialog } from '$lib/ipc';
  import {
    createCloneDialogController,
    type CloneDialogControllerState,
  } from './CloneDialog.controller';
  import CloneDialogForm from './CloneDialogForm.svelte';
  import CloneProgress from './CloneProgress.svelte';

  let {
    open,
    folderId,
    suggestedTargetPath,
    folders = [],
    isolatedMode = false,
    isolationStatePending = false,
    isolationStateFailed = false,
    isolationErrorMessage = null,
    onRetryIsolationCheck = undefined,
    onClose,
    onCloned,
    onCloseCoordinatorReady = undefined,
    cloneRepo = undefined,
    cancelClone = undefined,
    createChannel = undefined,
    generateOperationId = undefined,
    checkTargetPath = undefined,
    pickDirectory = undefined,
  }: CloneDialogProps = $props();

  const controller = createCloneDialogController({
    initialSuggestedTargetPath: untrack(() => suggestedTargetPath),
    initialFolderId: untrack(() => folderId),
    isOpen: () => open,
    getIsolatedMode: () => isolatedMode,
    getIsolationStatePending: () => isolationStatePending,
    getIsolationStateFailed: () => isolationStateFailed,
    getSuggestedTargetPath: () => suggestedTargetPath,
    getCloneRepo: () => cloneRepo,
    getCancelClone: () => cancelClone,
    getCreateChannel: () => createChannel,
    getGenerateOperationId: () => generateOperationId,
    getCheckTargetPath: () => checkTargetPath,
    onCloned: (result) => onCloned(result),
  });

  let stateTick = $state<number>(0);
  let browsingDirectory = $state<boolean>(false);
  let remoteUrlInputEl = $state<HTMLInputElement | null>(null);
  let wasOpen = false;
  let previousFocusTarget: CloneDialogFocusableTarget | null = null;

  const dialogState = $derived.by<CloneDialogControllerState>(() => {
    void stateTick;
    return controller.getState();
  });

  const isRunning = $derived<boolean>(
    dialogState.status === 'running' || dialogState.status === 'cancelling',
  );
  const redactedRemoteUrl = $derived<string | null>(
    dialogState.remoteUrl.trim().length > 0
      ? redactCloneText(dialogState.remoteUrl.trim())
      : null,
  );
  const sortedFolders = $derived<BookmarkFolder[]>(
    [...folders].sort((a, b) => a.sortOrder - b.sortOrder),
  );
  const showFolderSelector = $derived<boolean>(
    sortedFolders.length > 0 || dialogState.selectedFolderId.length > 0,
  );

  const titleId = 'clone-dialog-title';
  const descriptionId = 'clone-dialog-description';
  const remoteUrlInputId = 'clone-dialog-remote-url';
  const targetPathInputId = 'clone-dialog-target-path';
  const branchInputId = 'clone-dialog-branch';
  const authModeSelectId = 'clone-dialog-auth-mode';
  const folderSelectId = 'clone-dialog-folder-select';

  /** 归还打开对话框前的焦点目标 */
  function restorePreviousFocus(): void {
    const target = previousFocusTarget;
    previousFocusTarget = null;
    if (target !== null) {
      target.focus();
    }
  }

  /** 处理关闭请求（按钮 / 遮罩 / Escape）：克隆中拦截关闭并触发取消，非进行中安全关闭并恢复焦点 */
  function handleCloseRequest(): void {
    if (!controller.requestClose()) {
      return;
    }
    restorePreviousFocus();
    onClose();
  }

  /** 打开系统目录选择器选择克隆父目录，并结合远程地址自动拼接目标仓库子目录 */
  async function handleBrowseTargetDirectory(): Promise<void> {
    if (!open || isRunning || browsingDirectory) {
      return;
    }
    browsingDirectory = true;
    try {
      const picker = pickDirectory ?? pickDirectoryDialog;
      const outcome = await picker({
        title: '选择克隆存放的父目录',
        prompt: '选择文件夹',
        defaultPath: dialogState.targetPath.trim() || suggestedTargetPath,
        canCreateDirectories: true,
      });
      if (open && !isRunning && outcome.status === 'selected') {
        controller.setPickedBaseDirectory(outcome.path);
      }
    } catch {
      // 忽略目录选择器异常，保留当前输入
    } finally {
      browsingDirectory = false;
    }
  }

  // 订阅无头控制器状态变化
  $effect(() => {
    const unsubscribe = controller.subscribe(() => {
      untrack(() => {
        stateTick += 1;
      });
    });
    return () => {
      unsubscribe();
    };
  });

  // 挂载时注册原生窗口关闭协调器，卸载时释放流式通道并唤醒等待方
  $effect(() => {
    controller.markActive();
    const coordinator: CloneDialogCloseCoordinator = {
      isActive: () => controller.isActive(),
      cancelAndWaitForTerminal: () => controller.cancelAndWaitForTerminal(),
    };
    onCloseCoordinatorReady?.(coordinator);
    return () => {
      controller.dispose();
      onCloseCoordinatorReady?.(null);
    };
  });

  // 同步外部 D0 隔离态变更（例如冷启动 app_bootstrap 在组件构造后返回），自动将认证模式切换为非交互
  $effect(() => {
    const nextIsolated = isolatedMode;
    untrack(() => {
      controller.setIsolatedMode(nextIsolated);
    });
  });

  // 监测 open 开关切换：打开时捕获原焦点并重置会话，关闭时作废通道并恢复焦点
  $effect(() => {
    const isNowOpen = open;
    if (isNowOpen && !wasOpen) {
      wasOpen = true;
      untrack(() => {
        if (typeof document !== 'undefined' && previousFocusTarget === null) {
          previousFocusTarget = captureRestoreFocusTarget(
            document.activeElement,
          );
        }
        controller.resetForOpen(suggestedTargetPath, folderId);
      });
    } else if (!isNowOpen && wasOpen) {
      wasOpen = false;
      untrack(() => {
        controller.handleClosed();
        restorePreviousFocus();
      });
    }
  });

  // 弹窗打开且处于表单态时聚焦远程地址输入框
  $effect(() => {
    const el = remoteUrlInputEl;
    if (open && !dialogState.showProgressView && el !== null) {
      untrack(() => {
        el.focus();
      });
    }
  });

  // 打开期间在 window 上监听 Escape，避免在非交互 dialog 容器上挂 onkeydown 产生 a11y 告警
  $effect(() => {
    if (!open || typeof window === 'undefined') {
      return undefined;
    }
    const handleKeyDown = (event: KeyboardEvent): void => {
      if (event.defaultPrevented) {
        return;
      }
      if (event.key === 'Escape') {
        event.preventDefault();
        event.stopPropagation();
        handleCloseRequest();
      }
    };
    window.addEventListener('keydown', handleKeyDown);
    return () => {
      window.removeEventListener('keydown', handleKeyDown);
    };
  });
</script>

{#if open}
  <div class="clone-dialog-layer">
    <button
      type="button"
      class="clone-dialog-backdrop"
      tabindex={-1}
      aria-label="关闭克隆仓库对话框"
      onclick={handleCloseRequest}
    ></button>

    <div
      class="clone-dialog"
      role="dialog"
      aria-modal="true"
      aria-labelledby={titleId}
      aria-describedby={descriptionId}
      data-testid="clone-dialog"
      data-status={dialogState.status}
      data-focus-scope="global"
    >
      <header class="clone-dialog-header">
        <div class="clone-dialog-heading">
          <h2 id={titleId} class="clone-dialog-title">Clone Repository</h2>
          <p id={descriptionId} class="clone-dialog-subtitle">
            从远程 Git 地址克隆仓库到本地新目录，仅在完整交付后打开。
          </p>
        </div>

        <button
          type="button"
          class="clone-header-close-btn"
          aria-label="关闭克隆对话框"
          onclick={handleCloseRequest}
        >
          Esc
        </button>
      </header>

      <div class="clone-dialog-body">
        {#if dialogState.errorMessage !== null}
          <div
            class="clone-dialog-error"
            role="alert"
            data-testid="clone-dialog-error"
          >
            {dialogState.errorMessage}
          </div>
        {/if}

        {#if !dialogState.showProgressView}
          <CloneDialogForm
            remoteUrl={dialogState.remoteUrl}
            targetPath={dialogState.targetPath}
            branch={dialogState.branch}
            authMode={dialogState.authMode}
            {isolatedMode}
            {isolationStatePending}
            {isolationStateFailed}
            {isolationErrorMessage}
            {onRetryIsolationCheck}
            selectedFolderId={dialogState.selectedFolderId}
            {sortedFolders}
            {showFolderSelector}
            {isRunning}
            {browsingDirectory}
            {remoteUrlInputId}
            {targetPathInputId}
            {folderSelectId}
            {branchInputId}
            {authModeSelectId}
            onRemoteUrlInput={(value) => controller.setRemoteUrl(value)}
            onTargetPathInput={(value) => controller.setTargetPath(value)}
            onBrowseTargetDirectory={() => void handleBrowseTargetDirectory()}
            onSelectedFolderChange={(value) =>
              controller.setSelectedFolderId(value)}
            onBranchInput={(value) => controller.setBranch(value)}
            onAuthModeChange={(value) => controller.setAuthMode(value)}
            onRemoteUrlInputMount={(node) => {
              remoteUrlInputEl = node;
            }}
            onSubmit={() => void controller.submitClone()}
            onClose={handleCloseRequest}
          />
        {:else}
          <CloneProgress
            status={dialogState.status === 'idle' ? 'running' : dialogState.status}
            phase={dialogState.phase}
            percent={dialogState.percent}
            received={dialogState.received}
            total={dialogState.total}
            message={dialogState.progressMessage}
            targetPath={dialogState.targetPath}
            remoteUrl={redactedRemoteUrl}
            cancelling={dialogState.cancelling}
            cancelHint={dialogState.cancelHint}
            cleanupStatus={dialogState.cleanupStatus}
            retainedTempPath={dialogState.retainedTempPath}
            onCancel={() => void controller.cancelClone()}
          />

          <footer class="clone-dialog-footer">
            {#if !isRunning && dialogState.status !== 'completed'}
              <button
                type="button"
                class="clone-btn"
                onclick={() => controller.backToForm()}
              >
                返回修改
              </button>
            {/if}
            <button
              type="button"
              class="clone-btn"
              data-testid="clone-close-btn"
              onclick={handleCloseRequest}
            >
              {isRunning ? '取消并等待清理…' : '关闭'}
            </button>
          </footer>
        {/if}
      </div>
    </div>
  </div>
{/if}

<style>
  .clone-dialog-layer {
    position: fixed;
    inset: 0;
    z-index: 45;
    display: flex;
    align-items: flex-start;
    justify-content: center;
    padding-top: 8vh;
    padding-inline: var(--space-3);
    box-sizing: border-box;
  }

  .clone-dialog-backdrop {
    position: fixed;
    inset: 0;
    border: none;
    padding: 0;
    margin: 0;
    background: rgba(0, 0, 0, 0.38);
    cursor: default;
  }

  .clone-dialog {
    position: relative;
    z-index: 1;
    width: min(36rem, 100%);
    max-height: 82vh;
    display: flex;
    flex-direction: column;
    background: var(--bg-panel);
    color: var(--text-primary);
    border: var(--space-hairline) solid var(--border-strong);
    border-radius: var(--radius-md);
    font-family: var(--font-sans);
    font-size: var(--font-size-sm);
    line-height: var(--line-height-base);
    overflow: hidden;
  }

  .clone-dialog-header {
    display: flex;
    align-items: flex-start;
    justify-content: space-between;
    gap: var(--space-3);
    padding: var(--space-3);
    background: var(--bg-toolbar);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
  }

  .clone-dialog-heading {
    display: flex;
    flex-direction: column;
    gap: var(--space-half);
    min-width: 0;
  }

  .clone-dialog-title {
    margin: 0;
    font-size: var(--font-size-md);
    font-weight: 600;
    color: var(--text-primary);
  }

  .clone-dialog-subtitle {
    margin: 0;
    font-size: var(--font-size-xs);
    color: var(--text-muted);
  }

  .clone-header-close-btn {
    flex-shrink: 0;
    padding: var(--space-hairline) var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    color: var(--text-secondary);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    cursor: pointer;
  }

  .clone-header-close-btn:hover {
    background: var(--bg-surface-hover);
    color: var(--text-primary);
  }

  .clone-header-close-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .clone-dialog-body {
    display: flex;
    flex-direction: column;
    gap: var(--space-3);
    padding: var(--space-3);
    overflow-y: auto;
  }

  .clone-dialog-error {
    padding: var(--space-2) var(--space-3);
    border-radius: var(--radius-sm);
    background: var(--status-error-bg);
    color: var(--status-error-text);
    font-size: var(--font-size-xs);
    white-space: pre-line;
    word-break: break-word;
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
</style>
