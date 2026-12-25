<script lang="ts">
  // Working Copy 进行中操作（Merge/Rebase/Cherry-pick/Revert）与独立冲突状态横幅卡片
  import type {
    ActiveOperationBannerModel,
    OperationButtonDescriptor,
    StandaloneConflictBannerModel,
    StatusBannerActionKind,
  } from './statusBannerTypes';

  interface StatusBannerOperationCardsProps {
    /** 进行中仓库操作横幅视图模型 */
    operation: ActiveOperationBannerModel | null;
    /** 无进行中流程时的独立冲突横幅视图模型（如 stash apply 冲突） */
    conflicts: StandaloneConflictBannerModel | null;
    /** 当前在途横幅动作种类 */
    pendingAction: StatusBannerActionKind | null;
    /** 当前在途动作绑定的目标文件路径（用于外部编辑器按钮忙碌态） */
    pendingTargetPath: string | null;
    /** 跨入口共享的外部编辑器在途文件路径（同步展示打开中状态） */
    pendingEditorPath?: string | null;
    /** 点击 Continue / Skip / Abort 出口按钮回调 */
    onOperationButtonClick: (button: OperationButtonDescriptor) => void;
    /** 点击在外部编辑器打开冲突文件回调 */
    onOpenConflictInEditor: (conflictPath: string) => void;
  }

  let {
    operation,
    conflicts,
    pendingAction,
    pendingTargetPath,
    pendingEditorPath = null,
    onOperationButtonClick,
    onOpenConflictInEditor,
  }: StatusBannerOperationCardsProps = $props();
</script>

{#snippet conflictFileList(
  conflictedPaths: readonly string[],
  canOpenInEditor: boolean,
  openEditorDisabledReason: string | null,
)}
  {#if conflictedPaths.length > 0}
    <ul
      class="conflict-list"
      data-testid="status-banner-conflict-list"
      aria-label="冲突文件列表"
    >
      {#each conflictedPaths as conflictPath (conflictPath)}
        <li
          class="conflict-item"
          data-testid="status-banner-conflict-item"
          data-conflict-path={conflictPath}
        >
          <span class="conflict-path" title={conflictPath}>{conflictPath}</span>
          <button
            type="button"
            class="banner-btn banner-btn-compact"
            data-testid="status-banner-open-editor"
            data-editor-path={conflictPath}
            disabled={!canOpenInEditor}
            aria-disabled={!canOpenInEditor ? 'true' : undefined}
            title={openEditorDisabledReason ?? `在外部编辑器中打开 ${conflictPath}`}
            onclick={() => onOpenConflictInEditor(conflictPath)}
          >
            {#if (pendingAction === 'open_editor' && pendingTargetPath === conflictPath) || pendingEditorPath === conflictPath}
              打开中...
            {:else}
              用外部编辑器打开
            {/if}
          </button>
        </li>
      {/each}
    </ul>
  {/if}
{/snippet}

{#if operation}
  <div
    class={[
      'banner-card',
      operation.hasConflicts ? 'banner-danger' : 'banner-warning',
    ]}
    role="region"
    aria-label={operation.title}
    data-testid="status-banner-operation"
    data-operation-kind={operation.kind}
    data-conflict-count={operation.conflictCount}
  >
    <div class="banner-header">
      <span class="banner-icon" aria-hidden="true">
        <svg
          width="14"
          height="14"
          viewBox="0 0 16 16"
          fill="none"
          stroke="currentColor"
          stroke-width="1.5"
          stroke-linecap="round"
          stroke-linejoin="round"
        >
          <path d="M8 2.2l6 11H2z" />
          <path d="M8 6.2v3.3" />
          <circle cx="8" cy="11.5" r="0.6" fill="currentColor" />
        </svg>
      </span>

      <div class="banner-copy">
        <div class="banner-title-row">
          <strong class="banner-title">{operation.title}</strong>
          {#if operation.progressText}
            <span
              class="meta-pill"
              data-testid="status-banner-progress"
            >
              {operation.progressText}
            </span>
          {/if}
          {#if operation.hasConflicts}
            <span
              class="meta-pill meta-pill-danger"
              data-testid="status-banner-conflict-count"
            >
              {operation.conflictCount} 个冲突文件
            </span>
          {:else}
            <span
              class="meta-pill meta-pill-ready"
              data-testid="status-banner-conflicts-resolved"
            >
              冲突已全部解决
            </span>
          {/if}
        </div>
        <p class="banner-description">
          {#if operation.hasConflicts}
            请先在外部编辑器中解决下列冲突文件并暂存，随后可继续操作；也可按需中止当前流程。
          {:else}
            所有冲突均已解决，你可以继续完成当前流程或中止回退。
          {/if}
        </p>
      </div>

      <div class="banner-actions" role="group" aria-label="进行中操作出口">
        {#each operation.buttons as button (button.action)}
          <button
            type="button"
            class={[
              'banner-btn',
              button.action === 'continue' && 'banner-btn-primary',
              button.action === 'abort' && 'banner-btn-danger',
            ]}
            data-testid={`status-banner-action-${button.action}`}
            data-operation-action={button.action}
            disabled={!button.enabled}
            aria-disabled={!button.enabled ? 'true' : undefined}
            title={button.disabledReason ?? button.label}
            onclick={() => onOperationButtonClick(button)}
          >
            {#if pendingAction === button.action}
              处理中...
            {:else}
              {button.label}
            {/if}
          </button>
        {/each}
      </div>
    </div>

    {@render conflictFileList(
      operation.conflictedPaths,
      operation.canOpenInEditor,
      operation.openEditorDisabledReason,
    )}
  </div>
{/if}

{#if conflicts}
  <div
    class="banner-card banner-danger"
    role="region"
    aria-label={conflicts.title}
    data-testid="status-banner-conflicts"
    data-conflict-count={conflicts.conflictCount}
  >
    <div class="banner-header">
      <span class="banner-icon" aria-hidden="true">
        <svg
          width="14"
          height="14"
          viewBox="0 0 16 16"
          fill="none"
          stroke="currentColor"
          stroke-width="1.5"
          stroke-linecap="round"
          stroke-linejoin="round"
        >
          <path d="M8 2.2l6 11H2z" />
          <path d="M8 6.2v3.3" />
          <circle cx="8" cy="11.5" r="0.6" fill="currentColor" />
        </svg>
      </span>

      <div class="banner-copy">
        <div class="banner-title-row">
          <strong class="banner-title">{conflicts.title}</strong>
          <span
            class="meta-pill meta-pill-danger"
            data-testid="status-banner-conflict-count"
          >
            {conflicts.conflictCount} 个冲突文件
          </span>
        </div>
        <p class="banner-description">{conflicts.description}</p>
      </div>
    </div>

    {@render conflictFileList(
      conflicts.conflictedPaths,
      conflicts.canOpenInEditor,
      conflicts.openEditorDisabledReason,
    )}
  </div>
{/if}

<style>
  .banner-card {
    display: flex;
    flex-direction: column;
    gap: var(--space-2);
    padding: var(--space-2) var(--space-3);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-md);
    background: var(--bg-panel);
  }

  .banner-warning {
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
    border-color: var(--border-strong);
  }

  .banner-danger {
    background: var(--status-error-bg);
    color: var(--status-error-text);
    border-color: var(--border-strong);
  }

  .banner-header {
    display: flex;
    align-items: flex-start;
    gap: var(--space-2);
  }

  .banner-icon {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    margin-top: var(--space-half);
    flex-shrink: 0;
  }

  .banner-copy {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: column;
    gap: var(--space-half);
  }

  .banner-title-row {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-1);
  }

  .banner-title {
    font-size: var(--font-size-sm);
    font-weight: 600;
  }

  .banner-description {
    margin: 0;
    font-size: var(--font-size-xs);
    opacity: 0.9;
  }

  .meta-pill {
    display: inline-flex;
    align-items: center;
    padding: 0 var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-pill);
    background: var(--bg-surface);
    color: var(--text-primary);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    font-weight: 600;
  }

  .meta-pill-danger {
    background: var(--bg-panel);
    color: var(--status-error-text);
  }

  .meta-pill-ready {
    background: var(--status-success-bg);
    color: var(--status-success-text);
  }

  .banner-actions {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: flex-end;
    gap: var(--space-1);
    flex-shrink: 0;
  }

  .banner-btn {
    padding: var(--space-1) var(--space-2);
    border: var(--space-hairline) solid var(--border-strong);
    border-radius: var(--radius-sm);
    background: var(--bg-panel);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    font-weight: 500;
    cursor: pointer;
    white-space: nowrap;
  }

  .banner-btn:hover:not(:disabled) {
    background: var(--bg-surface-hover);
  }

  .banner-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .banner-btn:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }

  .banner-btn-primary {
    background: var(--accent-primary);
    border-color: var(--accent-primary);
    color: var(--accent-contrast);
  }

  .banner-btn-primary:hover:not(:disabled) {
    background: var(--accent-primary);
    opacity: 0.92;
  }

  .banner-btn-danger {
    background: var(--bg-panel);
    border-color: var(--status-error-text);
    color: var(--status-error-text);
  }

  .banner-btn-compact {
    padding: var(--space-half) var(--space-2);
  }

  .conflict-list {
    list-style: none;
    margin: 0;
    padding: var(--space-1) 0 0 0;
    border-top: var(--space-hairline) solid var(--border-subtle);
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
  }

  .conflict-item {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    padding: var(--space-half) var(--space-1);
    border-radius: var(--radius-sm);
    background: var(--bg-panel);
    color: var(--text-primary);
  }

  .conflict-path {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
  }
</style>
