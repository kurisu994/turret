<script lang="ts">
  // 仓库级本地撤销预览对话框（20C.3）：
  // - 仅在用户显式点击确认后才触发 repoExecuteUndo；取消、Esc、点击遮罩绝不执行写入或消费后端备份；
  // - 清晰区分加载中、预览错误、硬阻断（canExecute === false）、外部二次修改需勾选确认覆盖与常规可执行态；
  // - 完整支持暗/亮色主题变量、Tab 焦点陷阱、打开前焦点恢复与无障碍语义属性。
  import { onDestroy, untrack } from 'svelte';
  import type { CommandError } from '$lib/ipc';
  import type { UndoEntrySummary, UndoPreviewResponse } from '$lib/ipc_m2';
  import { previewRequiresOverwriteConfirmation } from '$stores/undo.svelte';
  import {
    captureModalPreviousFocus,
    handleModalTabCycle,
    type ModalCapturedFocus,
  } from '../shared/modal-focus-trap';
  import {
    collectUndoRelatedRefs,
    formatUndoConfirmButtonLabel,
    formatUndoCreatedAt,
    formatUndoTargetDisplay,
    getUndoActionKindLabel,
    getUndoExternalChangeKindLabel,
    getUndoScopeItemKindLabel,
    groupUndoScopeItems,
    hasNonEmptyDisplayValue,
    type UndoScopeGroup,
  } from './undoPreviewModel';

  interface UndoPreviewProps {
    /** 对话框是否处于打开状态 */
    open: boolean;
    /** 当前仓库展示名称（可选） */
    repoName?: string | null;
    /** 当前分支名称（可选） */
    headBranch?: string | null;
    /** 当前栈顶撤销条目摘要（用于补齐关联路径与引用上下文） */
    topEntry?: UndoEntrySummary | null;
    /** 是否正在拉取只读撤销预览 */
    previewLoading: boolean;
    /** 最新拉取到的撤销预览结果 */
    preview: UndoPreviewResponse | null;
    /** 拉取撤销预览失败时的结构化错误 */
    previewError: CommandError | null;
    /** 是否正在执行本地撤销恢复 */
    executing: boolean;
    /** 执行撤销失败时的结构化错误 */
    executeError: CommandError | null;
    /** 命中 StaleState 过期自动重拉预览后的中文警示文案 */
    staleNotice?: string | null;
    /** 用户是否已显式勾选确认覆盖外部二次修改 */
    overwriteConfirmed: boolean;
    /** 仓库是否处于写后待恢复阻断锁 */
    needsRecovery?: boolean;
    /** 恢复阻断锁原因说明 */
    recoveryReason?: string | null;
    /** 是否存在其他在途外部写操作 */
    externalBusy?: boolean;
    /** 勾选或取消覆盖外部二次修改复选框回调 */
    onOverwriteConfirmedChange: (confirmed: boolean) => void;
    /** 确认执行本地撤销回调 */
    onConfirm: () => void | Promise<void>;
    /** 手动重新拉取最新撤销预览回调 */
    onRefreshPreview?: () => void | Promise<void>;
    /** 取消并安全关闭预览回调（绝不触发写入或删除备份） */
    onCancel: () => void;
  }

  let {
    open,
    repoName = null,
    headBranch = null,
    topEntry = null,
    previewLoading,
    preview,
    previewError,
    executing,
    executeError,
    staleNotice = null,
    overwriteConfirmed,
    needsRecovery = false,
    recoveryReason = null,
    externalBusy = false,
    onOverwriteConfirmedChange,
    onConfirm,
    onRefreshPreview = undefined,
    onCancel,
  }: UndoPreviewProps = $props();

  let dialogEl = $state<HTMLDivElement | null>(null);
  let cancelBtnEl = $state<HTMLButtonElement | null>(null);
  let previousFocus: ModalCapturedFocus | null = null;
  let wasOpen = false;

  onDestroy(() => {
    previousFocus?.restore();
    previousFocus = null;
  });

  // 打开瞬间捕获原有焦点，关闭时自动归还焦点，保证键盘操作连贯
  $effect(() => {
    const isOpenNow = open;
    if (isOpenNow && !wasOpen) {
      wasOpen = true;
      untrack(() => {
        previousFocus = captureModalPreviousFocus();
      });
    } else if (!isOpenNow && wasOpen) {
      wasOpen = false;
      untrack(() => {
        previousFocus?.restore();
        previousFocus = null;
      });
    }
  });

  // 打开后将初始焦点默认停靠至安全取消按钮；执行中所有控件禁用时主动聚焦对话框容器（tabindex=-1），防止焦点漂移（W1B-R1-P2-04）
  $effect(() => {
    if (!open) {
      return;
    }
    if (executing) {
      const targetDialog = dialogEl;
      if (targetDialog !== null) {
        untrack(() => {
          targetDialog.focus?.();
        });
      }
      return;
    }
    const targetBtn = cancelBtnEl;
    if (targetBtn !== null) {
      untrack(() => {
        const active =
          typeof document !== 'undefined' ? document.activeElement : null;
        if (
          active === null ||
          active === dialogEl ||
          !(dialogEl?.contains?.(active) ?? false)
        ) {
          targetBtn.focus?.();
        }
      });
    }
  });

  function requestSafeClose(): void {
    if (executing) {
      return;
    }
    onCancel();
  }

  // 打开期间挂载捕获阶段键盘监听：Esc 安全关闭（执行中禁用）、Tab 模态内循环
  $effect(() => {
    if (
      !open ||
      typeof window === 'undefined' ||
      typeof window.addEventListener !== 'function'
    ) {
      return;
    }
    const handleKeyDown = (event: KeyboardEvent): void => {
      if (event.key === 'Escape') {
        event.preventDefault();
        event.stopPropagation();
        requestSafeClose();
        return;
      }
      if (event.key === 'Tab') {
        handleModalTabCycle(event, dialogEl);
      }
    };
    window.addEventListener('keydown', handleKeyDown, true);
    return () => {
      window.removeEventListener('keydown', handleKeyDown, true);
    };
  });

  const actionKindLabel = $derived<string | null>(
    preview !== null
      ? getUndoActionKindLabel(preview.actionKind)
      : topEntry !== null
        ? getUndoActionKindLabel(topEntry.actionKind)
        : null,
  );
  const summaryText = $derived<string | null>(
    preview?.summary ?? topEntry?.summary ?? null,
  );
  const createdAtText = $derived<string | null>(
    preview !== null
      ? formatUndoCreatedAt(preview.createdAtMs)
      : topEntry !== null
        ? formatUndoCreatedAt(topEntry.createdAtMs)
        : null,
  );
  const relatedRefs = $derived<string[]>(
    collectUndoRelatedRefs(preview, topEntry, headBranch),
  );
  const scopeGroups = $derived<UndoScopeGroup[]>(
    preview !== null ? groupUndoScopeItems(preview.scopeItems) : [],
  );
  const externalChanges = $derived(preview?.externalChanges ?? []);
  const isHardBlocked = $derived<boolean>(
    preview !== null && !preview.canExecute,
  );
  const requiresOverwrite = $derived<boolean>(
    previewRequiresOverwriteConfirmation(preview),
  );
  const isSubmitDisabled = $derived<boolean>(
    !open ||
      previewLoading ||
      executing ||
      needsRecovery ||
      (externalBusy && !executing) ||
      preview === null ||
      isHardBlocked ||
      (requiresOverwrite && !overwriteConfirmed),
  );
  const confirmButtonLabel = $derived<string>(
    formatUndoConfirmButtonLabel({
      executing,
      preview,
      requiresOverwriteConfirmation: requiresOverwrite,
    }),
  );
  const showExecuteErrorBanner = $derived<boolean>(
    executeError !== null &&
      !(executeError.code === 'StaleState' && staleNotice !== null),
  );

  function handleOverwriteCheckboxChange(event: Event): void {
    const target = event.currentTarget as HTMLInputElement | null;
    onOverwriteConfirmedChange(target?.checked === true);
  }

  function handleConfirmClick(): void {
    if (isSubmitDisabled) {
      return;
    }
    void onConfirm();
  }
</script>

{#if open}
  <div class="undo-dialog-layer" data-testid="undo-preview-layer">
    <button
      type="button"
      class="undo-dialog-backdrop"
      tabindex={-1}
      aria-label="关闭撤销预览对话框"
      data-testid="undo-preview-backdrop"
      disabled={executing}
      onclick={requestSafeClose}
    ></button>

    <div
      {@attach (node) => {
        dialogEl = node;
        return () => {
          if (dialogEl === node) {
            dialogEl = null;
          }
        };
      }}
      class="undo-dialog"
      role="dialog"
      aria-modal="true"
      aria-labelledby="undo-preview-title"
      aria-describedby="undo-preview-subtitle"
      tabindex={-1}
      data-testid="undo-preview-dialog"
      data-can-execute={preview?.canExecute === true ? 'true' : 'false'}
      data-requires-overwrite={requiresOverwrite ? 'true' : 'false'}
      data-executing={executing ? 'true' : 'false'}
    >
      <header class="undo-dialog-header">
        <div class="undo-header-title-wrap">
          <svg
            class="undo-header-icon"
            viewBox="0 0 16 16"
            fill="none"
            stroke="currentColor"
            stroke-width="1.5"
            stroke-linecap="round"
            stroke-linejoin="round"
            aria-hidden="true"
          >
            <path d="M5.25 4.25 2.5 7l2.75 2.75" />
            <path d="M3 7h6.25a4 4 0 1 1 0 8H7" />
          </svg>
          <div>
            <h2 id="undo-preview-title" class="undo-dialog-title">
              撤销本地操作预览
            </h2>
            <p id="undo-preview-subtitle" class="undo-dialog-subtitle">
              仅恢复本地仓库记录，绝不自动推送或修改远端分支；取消不会消耗撤销备份。
            </p>
          </div>
        </div>

        <button
          type="button"
          class="undo-dialog-esc"
          data-testid="undo-preview-close-btn"
          aria-label="关闭撤销预览"
          disabled={executing}
          onclick={requestSafeClose}
        >
          Esc
        </button>
      </header>

      <div class="undo-dialog-body">
        {#if needsRecovery}
          <div
            class="undo-alert undo-alert-error"
            role="alert"
            data-testid="undo-preview-recovery-blocked"
          >
            <strong>仓库当前处于恢复阻断锁：</strong>
            <span>
              {recoveryReason ?? '请先关闭预览并点击顶部「刷新恢复」核对仓库状态后再执行撤销。'}
            </span>
          </div>
        {/if}

        {#if staleNotice}
          <div
            class="undo-alert undo-alert-warning"
            role="status"
            data-testid="undo-preview-stale-notice"
          >
            <strong>预览状态已过期并已刷新：</strong>
            <span>{staleNotice}</span>
          </div>
        {/if}

        {#if showExecuteErrorBanner && executeError}
          <div
            class="undo-alert undo-alert-error"
            role="alert"
            data-testid="undo-preview-execute-error"
            data-error-code={executeError.code}
          >
            <strong>执行撤销失败（{executeError.code}）：</strong>
            <span>{executeError.message}</span>
          </div>
        {/if}

        {#if previewLoading}
          <section
            class="undo-loading-card"
            role="status"
            aria-busy="true"
            data-testid="undo-preview-loading"
          >
            <div class="undo-loading-title">正在读取最新仓库状态并生成撤销预览…</div>
            <div class="undo-skeleton-line undo-skeleton-wide" aria-hidden="true"></div>
            <div class="undo-skeleton-line undo-skeleton-mid" aria-hidden="true"></div>
            <div class="undo-skeleton-line undo-skeleton-short" aria-hidden="true"></div>
          </section>
        {:else if previewError !== null && preview === null}
          <section
            class="undo-alert undo-alert-error undo-error-card"
            role="alert"
            data-testid="undo-preview-error"
            data-error-code={previewError.code}
          >
            <strong>无法加载撤销预览（{previewError.code}）</strong>
            <p class="undo-error-message">{previewError.message}</p>
            <p class="undo-error-hint">
              请确认当前仓库存在可撤销的本地操作且目录无外部 Git 锁占用后重试。
            </p>
          </section>
        {:else if preview !== null}
          <!-- 1. 即将撤销的操作摘要 -->
          <section class="undo-summary-card" data-testid="undo-preview-summary">
            <div class="undo-summary-head">
              {#if actionKindLabel}
                <span class="undo-kind-badge" data-testid="undo-preview-action-kind">
                  {actionKindLabel}
                </span>
              {/if}
              {#if createdAtText}
                <span class="undo-timestamp" data-testid="undo-preview-created-at">
                  记录时间：{createdAtText}
                </span>
              {/if}
            </div>

            {#if summaryText}
              <p class="undo-summary-text" data-testid="undo-preview-summary-text">
                {summaryText}
              </p>
            {/if}

            <div class="undo-meta-row">
              {#if repoName}
                <span class="undo-meta-chip" data-testid="undo-preview-repo-name">
                  仓库：{repoName}
                </span>
              {/if}
              {#if relatedRefs.length > 0}
                <span class="undo-meta-chip" data-testid="undo-preview-related-refs">
                  关联引用：{relatedRefs.join('、')}
                </span>
              {/if}
              <span class="undo-meta-chip undo-meta-mono">
                版本：state v{preview.observedStateVersion} / index v{preview.observedIndexVersion}
              </span>
            </div>
          </section>

          <!-- 2. 硬阻断提示（canExecute === false 时严禁执行） -->
          {#if isHardBlocked}
            <section
              class="undo-alert undo-alert-error"
              role="alert"
              data-testid="undo-preview-blocked"
            >
              <strong>无法执行撤销（已强制阻断）</strong>
              <p class="undo-alert-detail" data-testid="undo-preview-blocking-reason">
                {preview.blockingReason ??
                  '当前仓库命中安全阻断条件，即使勾选覆盖也不允许执行此次撤销。'}
              </p>
            </section>
          {/if}

          <!-- 3. 撤销影响范围列表（按引用 / 暂存区 / 工作区 / Stash 分类展示新旧值对比） -->
          <section class="undo-section" data-testid="undo-preview-scope-section">
            <header class="undo-section-header">
              <h3 class="undo-section-title">撤销影响范围</h3>
              <span class="undo-section-count">共 {preview.scopeItems.length} 项</span>
            </header>

            {#if scopeGroups.length === 0}
              <p class="undo-empty-hint" data-testid="undo-preview-scope-empty">
                本次撤销未返回具体变更范围明细。
              </p>
            {:else}
              <div class="undo-scope-groups" data-testid="undo-preview-scope-list">
                {#each scopeGroups as group (group.key)}
                  <div
                    class="undo-scope-group"
                    data-testid={`undo-scope-group-${group.key}`}
                  >
                    <div class="undo-scope-group-title">{group.title}</div>
                    <ul class="undo-item-list">
                      {#each group.items as item, idx (`${item.kind}:${item.target}:${idx}`)}
                        <li
                          class="undo-scope-item"
                          data-testid="undo-scope-item"
                          data-scope-kind={item.kind}
                        >
                          <div class="undo-item-top">
                            <span class="undo-item-badge">
                              {getUndoScopeItemKindLabel(item.kind)}
                            </span>
                            <code
                              class="undo-item-target"
                              data-testid="undo-scope-target"
                            >{formatUndoTargetDisplay(item.target)}</code>
                          </div>
                          <p class="undo-item-desc">{item.description}</p>

                          {#if hasNonEmptyDisplayValue(item.currentValue) || hasNonEmptyDisplayValue(item.restoreTargetValue)}
                            <div
                              class="undo-value-diff"
                              data-testid="undo-scope-value-diff"
                            >
                              <div class="undo-value-row undo-value-before">
                                <span class="undo-value-label">当前值</span>
                                <code class="undo-value-code">
                                  {hasNonEmptyDisplayValue(item.currentValue)
                                    ? item.currentValue
                                    : '（无）'}
                                </code>
                              </div>
                              <span class="undo-value-arrow" aria-hidden="true">→</span>
                              <div class="undo-value-row undo-value-after">
                                <span class="undo-value-label">恢复为</span>
                                <code class="undo-value-code">
                                  {hasNonEmptyDisplayValue(item.restoreTargetValue)
                                    ? item.restoreTargetValue
                                    : '（无 / 移除）'}
                                </code>
                              </div>
                            </div>
                          {/if}
                        </li>
                      {/each}
                    </ul>
                  </div>
                {/each}
              </div>
            {/if}
          </section>

          <!-- 4. 外部二次修改检测与显式覆盖确认 -->
          {#if externalChanges.length > 0 || requiresOverwrite}
            <section
              class="undo-external-section"
              data-testid="undo-preview-external-warning"
            >
              <header class="undo-section-header">
                <h3 class="undo-section-title undo-external-title">
                  检测到外部二次修改（{externalChanges.length} 项）
                </h3>
              </header>

              <p class="undo-external-lead" data-testid="undo-preview-external-lead">
                {#if isHardBlocked}
                  以下仓库状态已发生变化并触发强制阻断，须先在工作区处理后再重新预览。
                {:else}
                  自原操作完成后仓库出现以下外部变化（供重验与风险核对）；实际恢复范围以上方「撤销影响范围」为准，确认后仅会覆盖恢复范围内受影响的改动。
                {/if}
              </p>

              {#if externalChanges.length > 0}
                <ul class="undo-item-list" data-testid="undo-preview-external-list">
                  {#each externalChanges as change, idx (`${change.kind}:${change.target}:${idx}`)}
                    <li
                      class="undo-external-item"
                      data-testid="undo-external-change-item"
                      data-external-kind={change.kind}
                    >
                      <div class="undo-item-top">
                        <span class="undo-external-badge">
                          {getUndoExternalChangeKindLabel(change.kind)}
                        </span>
                        <code
                          class="undo-item-target"
                          data-testid="undo-external-target"
                        >{formatUndoTargetDisplay(change.target)}</code>
                      </div>
                      <p class="undo-item-desc">{change.description}</p>

                      {#if hasNonEmptyDisplayValue(change.expectedPostWriteValue) || hasNonEmptyDisplayValue(change.actualCurrentValue)}
                        <div class="undo-value-diff undo-external-diff">
                          <div class="undo-value-row">
                            <span class="undo-value-label">操作后预期</span>
                            <code class="undo-value-code">
                              {hasNonEmptyDisplayValue(change.expectedPostWriteValue)
                                ? change.expectedPostWriteValue
                                : '（无）'}
                            </code>
                          </div>
                          <span class="undo-value-arrow" aria-hidden="true">/</span>
                          <div class="undo-value-row">
                            <span class="undo-value-label">当前实际</span>
                            <code class="undo-value-code">
                              {hasNonEmptyDisplayValue(change.actualCurrentValue)
                                ? change.actualCurrentValue
                                : '（无）'}
                            </code>
                          </div>
                        </div>
                      {/if}
                    </li>
                  {/each}
                </ul>
              {/if}

              {#if requiresOverwrite && !isHardBlocked}
                <label
                  class="undo-overwrite-confirm"
                  data-testid="undo-preview-overwrite-confirm-label"
                >
                  <input
                    type="checkbox"
                    class="undo-overwrite-checkbox"
                    data-testid="undo-preview-overwrite-checkbox"
                    checked={overwriteConfirmed}
                    disabled={executing || previewLoading}
                    onchange={handleOverwriteCheckboxChange}
                  />
                  <span>
                    我已核对上述变化，允许撤销操作覆盖恢复范围内的改动。
                  </span>
                </label>
              {/if}
            </section>
          {/if}
        {/if}
      </div>

      <footer class="undo-dialog-footer">
        {#if onRefreshPreview !== undefined}
          <button
            type="button"
            class="undo-btn undo-btn-secondary"
            data-testid={previewError !== null && preview === null
              ? 'undo-preview-retry-btn'
              : 'undo-preview-refresh-btn'}
            disabled={previewLoading || executing}
            onclick={() => {
              void onRefreshPreview?.();
            }}
          >
            {previewError !== null && preview === null ? '重试加载预览' : '重新预览'}
          </button>
        {/if}

        <div class="undo-footer-primary-group">
          <button
            {@attach (node) => {
              cancelBtnEl = node;
              return () => {
                if (cancelBtnEl === node) {
                  cancelBtnEl = null;
                }
              };
            }}
            type="button"
            class="undo-btn"
            data-testid="undo-preview-cancel-btn"
            disabled={executing}
            onclick={requestSafeClose}
          >
            {previewError !== null && preview === null ? '关闭' : '取消'}
          </button>

          <button
            type="button"
            class={[
              'undo-btn',
              requiresOverwrite && !isHardBlocked
                ? 'undo-btn-danger'
                : 'undo-btn-primary',
            ]}
            data-testid="undo-preview-confirm-btn"
            disabled={isSubmitDisabled}
            aria-disabled={isSubmitDisabled ? 'true' : undefined}
            aria-busy={executing ? 'true' : undefined}
            onclick={handleConfirmClick}
          >
            {confirmButtonLabel}
          </button>
        </div>
      </footer>
    </div>
  </div>
{/if}

<style>
  .undo-dialog-layer {
    position: fixed;
    inset: 0;
    z-index: 68;
    display: flex;
    align-items: center;
    justify-content: center;
    padding: var(--branch-dialog-pad-y) var(--branch-dialog-pad-x);
  }

  .undo-dialog-backdrop {
    position: absolute;
    inset: 0;
    border: none;
    background: var(--branch-dialog-backdrop);
    cursor: default;
  }

  .undo-dialog {
    position: relative;
    z-index: 1;
    display: flex;
    flex-direction: column;
    width: 100%;
    max-width: min(620px, calc(100vw - 24px));
    max-height: var(--branch-dialog-max-height);
    border: var(--space-hairline) solid var(--border-strong);
    border-radius: var(--radius-md);
    background: var(--bg-panel);
    color: var(--text-primary);
    box-shadow: var(--branch-dialog-shadow);
    overflow: hidden;
  }

  .undo-dialog:focus {
    outline: none;
  }

  .undo-dialog:focus-visible {
    outline: none;
    box-shadow: var(--branch-dialog-shadow), var(--focus-ring);
  }

  .undo-dialog-header {
    display: flex;
    align-items: flex-start;
    justify-content: space-between;
    gap: var(--space-2);
    padding: var(--branch-dialog-pad-y) var(--branch-dialog-pad-x);
    background: var(--bg-toolbar);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
  }

  .undo-header-title-wrap {
    display: flex;
    align-items: flex-start;
    gap: var(--space-2);
    min-width: 0;
  }

  .undo-header-icon {
    width: 16px;
    height: 16px;
    margin-top: 2px;
    flex-shrink: 0;
    color: var(--accent-primary);
  }

  .undo-dialog-title {
    margin: 0;
    font-size: var(--font-size-md);
    font-weight: 600;
    color: var(--text-primary);
  }

  .undo-dialog-subtitle {
    margin: 2px 0 0;
    font-size: var(--font-size-xs);
    color: var(--text-secondary);
  }

  .undo-dialog-esc {
    padding: var(--space-half) var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    color: var(--text-primary);
    font-size: var(--font-size-xs);
    cursor: pointer;
    flex-shrink: 0;
  }

  .undo-dialog-esc:hover:not(:disabled) {
    background: var(--bg-surface-hover);
  }

  .undo-dialog-esc:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .undo-dialog-esc:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }

  .undo-dialog-body {
    display: flex;
    flex-direction: column;
    gap: var(--branch-dialog-gap);
    padding: var(--branch-dialog-pad-y) var(--branch-dialog-pad-x);
    overflow-y: auto;
    min-height: 0;
  }

  .undo-alert {
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
    padding: var(--space-2) var(--space-3);
    border: var(--space-hairline) solid transparent;
    border-radius: var(--radius-sm);
    font-size: var(--font-size-xs);
    line-height: var(--line-height-base);
  }

  .undo-alert-warning {
    background: var(--branch-notice-warning-bg);
    border-color: var(--branch-notice-warning-border);
    color: var(--branch-notice-warning-text);
  }

  .undo-alert-error {
    background: var(--branch-notice-error-bg);
    border-color: var(--branch-notice-error-border);
    color: var(--branch-notice-error-text);
  }

  .undo-alert-detail,
  .undo-error-message,
  .undo-error-hint {
    margin: 0;
  }

  .undo-error-hint {
    color: var(--text-secondary);
  }

  .undo-loading-card {
    display: flex;
    flex-direction: column;
    gap: var(--space-2);
    padding: var(--space-3);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
  }

  .undo-loading-title {
    font-size: var(--font-size-sm);
    color: var(--text-secondary);
  }

  .undo-skeleton-line {
    height: 10px;
    border-radius: var(--radius-sm);
    background: var(--border-subtle);
    opacity: 0.65;
  }

  .undo-skeleton-wide {
    width: 88%;
  }

  .undo-skeleton-mid {
    width: 64%;
  }

  .undo-skeleton-short {
    width: 42%;
  }

  .undo-summary-card {
    display: flex;
    flex-direction: column;
    gap: var(--space-1-5);
    padding: var(--branch-summary-pad-y) var(--branch-summary-pad-x);
    border: var(--space-hairline) solid var(--branch-summary-border);
    border-radius: var(--radius-sm);
    background: var(--branch-summary-bg);
  }

  .undo-summary-head {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
  }

  .undo-kind-badge {
    display: inline-flex;
    align-items: center;
    padding: 1px var(--space-1-5);
    border: var(--space-hairline) solid var(--branch-direction-border);
    border-radius: var(--radius-pill);
    background: var(--branch-direction-bg);
    color: var(--branch-direction-text);
    font-size: var(--font-size-xs);
    font-weight: 600;
  }

  .undo-timestamp {
    font-size: var(--font-size-xs);
    font-variant-numeric: tabular-nums;
    color: var(--text-muted);
  }

  .undo-summary-text {
    margin: 0;
    font-size: var(--font-size-sm);
    font-weight: 600;
    color: var(--text-primary);
    word-break: break-word;
  }

  .undo-meta-row {
    display: flex;
    flex-wrap: wrap;
    gap: var(--space-1-5);
    font-size: var(--font-size-xs);
    color: var(--text-secondary);
  }

  .undo-meta-chip {
    padding: 1px var(--space-1-5);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-panel);
  }

  .undo-meta-mono {
    font-family: var(--font-mono);
    font-variant-numeric: tabular-nums;
  }

  .undo-section {
    display: flex;
    flex-direction: column;
    gap: var(--space-1-5);
  }

  .undo-section-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
  }

  .undo-section-title {
    margin: 0;
    font-size: var(--font-size-xs);
    font-weight: 600;
    color: var(--text-secondary);
    letter-spacing: var(--letter-spacing-heading);
  }

  .undo-section-count {
    font-size: var(--font-size-xs);
    font-variant-numeric: tabular-nums;
    color: var(--text-muted);
  }

  .undo-empty-hint {
    margin: 0;
    padding: var(--space-2);
    border: var(--space-hairline) dashed var(--border-subtle);
    border-radius: var(--radius-sm);
    font-size: var(--font-size-xs);
    color: var(--text-muted);
  }

  .undo-scope-groups {
    display: flex;
    flex-direction: column;
    gap: var(--space-2);
  }

  .undo-scope-group {
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
  }

  .undo-scope-group-title {
    font-size: var(--font-size-xs);
    font-weight: 600;
    color: var(--text-primary);
  }

  .undo-item-list {
    display: flex;
    flex-direction: column;
    gap: var(--space-1-5);
    margin: 0;
    padding: 0;
    list-style: none;
  }

  .undo-scope-item,
  .undo-external-item {
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
    padding: var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    font-size: var(--font-size-xs);
  }

  .undo-external-section {
    display: flex;
    flex-direction: column;
    gap: var(--space-2);
    padding: var(--space-2) var(--space-3);
    border: var(--space-hairline) solid var(--branch-risk-medium-border);
    border-radius: var(--radius-sm);
    background: var(--branch-risk-medium-bg);
  }

  .undo-external-title {
    color: var(--branch-risk-medium-text);
  }

  .undo-external-lead {
    margin: 0;
    font-size: var(--font-size-xs);
    color: var(--branch-risk-medium-text);
  }

  .undo-external-item {
    background: var(--bg-panel);
    border-color: var(--branch-risk-medium-border);
  }

  .undo-item-top {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-1-5);
  }

  .undo-item-badge {
    padding: 1px var(--space-1);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-panel);
    color: var(--text-secondary);
    font-weight: 600;
    flex-shrink: 0;
  }

  .undo-external-badge {
    padding: 1px var(--space-1);
    border: var(--space-hairline) solid var(--branch-risk-high-border);
    border-radius: var(--radius-sm);
    background: var(--branch-risk-high-bg);
    color: var(--branch-risk-high-text);
    font-weight: 600;
    flex-shrink: 0;
  }

  .undo-item-target {
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    color: var(--text-primary);
    white-space: pre-wrap;
    word-break: break-all;
    padding: 0 var(--space-1);
    border-radius: var(--radius-sm);
    background: var(--bg-panel);
  }

  .undo-item-desc {
    margin: 0;
    color: var(--text-secondary);
    line-height: var(--line-height-base);
    word-break: break-word;
  }

  .undo-value-diff {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-1-5);
    padding: var(--space-1) var(--space-1-5);
    border-radius: var(--radius-sm);
    background: var(--bg-panel);
    border: var(--space-hairline) solid var(--border-subtle);
  }

  .undo-value-row {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1);
    min-width: 0;
    max-width: 100%;
  }

  .undo-value-label {
    color: var(--text-muted);
    flex-shrink: 0;
  }

  .undo-value-code {
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    color: var(--text-primary);
    white-space: pre-wrap;
    word-break: break-all;
  }

  .undo-value-before .undo-value-code {
    color: var(--diff-del-text);
  }

  .undo-value-after .undo-value-code {
    color: var(--diff-add-text);
  }

  .undo-value-arrow {
    color: var(--text-muted);
    font-family: var(--font-mono);
  }

  .undo-overwrite-confirm {
    display: flex;
    align-items: flex-start;
    gap: var(--space-2);
    padding: var(--space-2);
    border: var(--space-hairline) solid var(--branch-risk-high-border);
    border-radius: var(--radius-sm);
    background: var(--bg-panel);
    color: var(--text-primary);
    font-size: var(--font-size-xs);
    font-weight: 500;
    cursor: pointer;
    user-select: none;
  }

  .undo-overwrite-checkbox {
    margin-top: 2px;
    flex-shrink: 0;
    cursor: pointer;
  }

  .undo-dialog-footer {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    padding: var(--branch-dialog-pad-y) var(--branch-dialog-pad-x);
    background: var(--bg-toolbar);
    border-top: var(--space-hairline) solid var(--border-subtle);
  }

  .undo-footer-primary-group {
    display: inline-flex;
    align-items: center;
    gap: var(--space-2);
    margin-left: auto;
  }

  .undo-btn {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    height: var(--control-height);
    padding: 0 var(--space-3);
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

  .undo-btn:hover:not(:disabled) {
    background: var(--bg-surface-hover);
    border-color: var(--border-strong);
  }

  .undo-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .undo-btn:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }

  .undo-btn-primary {
    background: var(--accent-primary);
    border-color: var(--accent-primary);
    color: var(--accent-contrast);
  }

  .undo-btn-primary:hover:not(:disabled) {
    filter: brightness(0.94);
    background: var(--accent-primary);
    border-color: var(--accent-primary);
  }

  .undo-btn-danger {
    background: var(--btn-danger-bg);
    border-color: var(--btn-danger-border);
    color: var(--btn-danger-text);
  }

  .undo-btn-danger:hover:not(:disabled) {
    background: var(--btn-danger-hover-bg);
    border-color: var(--btn-danger-hover-border);
  }

  .undo-btn-danger:disabled {
    background: var(--btn-danger-disabled-bg);
    color: var(--btn-danger-disabled-text);
  }
</style>
