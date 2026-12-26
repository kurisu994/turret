<script lang="ts">
  // Working Copy Amend 模式提示横幅组：HEAD 漂移/基准未就绪确认、已推送上游提示、根/合并结构说明、仅改说明提示与加载错误
  import type { CommandError } from '$lib/ipc';
  import type { AmendBaselineState } from '$stores/draft.svelte';

  interface ComposerAmendBannersProps {
    /** 当前是否处于 Amend 勾选态 */
    displayAmend: boolean;
    /** Amend 基准是否正在加载 */
    displayAmendLoading: boolean;
    /** 当前 Amend 基准信息 */
    displayAmendBaseline: AmendBaselineState | null;
    /** 是否需要显式确认漂移后的新 HEAD 目标 */
    displayAmendTargetConfirmationRequired: boolean;
    /** 漂移前的原 HEAD OID */
    displayAmendDriftedFromHeadOid: string | null;
    /** 当前仓库生效的 HEAD OID */
    currentEffectiveHeadOid: string | null;
    /** 已加载的 Amend 基准是否与当前 HEAD 匹配 */
    isAmendBaselineMatchedForHead: boolean;
    /** Amend 基准未就绪原因说明 */
    amendNotReadyReason: string | null;
    /** 是否展示目标漂移/基准未就绪确认横幅 */
    showAmendTargetConfirmationBanner: boolean;
    /** 是否处于仅修改提交说明（Message-only Amend）模式 */
    isMessageOnlyAmend: boolean;
    /** 已脱敏的 Amend 基准加载错误 */
    sanitizedAmendError: CommandError | null;
    /** 面板当前是否处于忙碌态 */
    effectiveBusy: boolean;
    /** 重新加载当前 HEAD 的 Amend 基准回调 */
    onReloadAmendBaseline: () => void;
    /** 确认新 HEAD Amend 目标回调（参数指示是否采用新 HEAD 提交说明） */
    onConfirmAmendTarget: (applyBaselineMessage: boolean) => void;
    /** 取消 Amend 并恢复原稿回调 */
    onCancelAmend: () => void;
    /** 关闭 Amend 基准加载错误提示回调 */
    onDismissAmendError: () => void;
  }

  let {
    displayAmend,
    displayAmendLoading,
    displayAmendBaseline,
    displayAmendTargetConfirmationRequired,
    displayAmendDriftedFromHeadOid,
    currentEffectiveHeadOid,
    isAmendBaselineMatchedForHead,
    amendNotReadyReason,
    showAmendTargetConfirmationBanner,
    isMessageOnlyAmend,
    sanitizedAmendError,
    effectiveBusy,
    onReloadAmendBaseline,
    onConfirmAmendTarget,
    onCancelAmend,
    onDismissAmendError,
  }: ComposerAmendBannersProps = $props();
</script>

<!-- Amend 目标漂移/基准未就绪确认横幅（R1-P1-01：保留用户已编辑内容，未显式确认新 HEAD 前阻断提交与 AI 生成） -->
{#if showAmendTargetConfirmationBanner}
  <div
    class="amend-banner amend-banner-warning"
    role="alert"
    data-testid="composer-amend-drift-banner"
    data-drifted-from={displayAmendDriftedFromHeadOid ?? ''}
    data-current-head={currentEffectiveHeadOid ?? ''}
    data-baseline-matched={isAmendBaselineMatchedForHead ? 'true' : 'false'}
  >
    <strong class="amend-banner-title">
      {displayAmendTargetConfirmationRequired
        ? '仓库 HEAD 已变更，请先确认 Amend 目标'
        : 'Amend 基准尚未就绪'}
    </strong>
    <p class="amend-banner-text">
      {#if displayAmendTargetConfirmationRequired}
        当前仓库 HEAD 已从
        {displayAmendDriftedFromHeadOid ? displayAmendDriftedFromHeadOid.slice(0, 7) : '旧提交'}
        变更为
        {currentEffectiveHeadOid ? currentEffectiveHeadOid.slice(0, 7) : '新提交'}
        {#if isAmendBaselineMatchedForHead && displayAmendBaseline}
          （新 HEAD 标题：{displayAmendBaseline.headSubject}）
        {/if}
        。您的当前编辑内容已完整保留，确认目标或取消 Amend 前已暂停提交与 AI 生成。
      {:else}
        {amendNotReadyReason ?? '当前 Amend 基准尚未加载完成或与 HEAD 不匹配，请重新加载基准后再执行 Amend。'}
      {/if}
    </p>
    <div class="amend-drift-actions">
      {#if !isAmendBaselineMatchedForHead}
        <button
          type="button"
          class="composer-btn composer-btn-compact composer-btn-primary"
          data-testid="composer-amend-reload-baseline-btn"
          disabled={effectiveBusy || displayAmendLoading}
          onclick={onReloadAmendBaseline}
        >
          {displayAmendLoading ? '正在加载新 HEAD 基准...' : '重新加载新 HEAD 基准'}
        </button>
      {:else if displayAmendTargetConfirmationRequired}
        <button
          type="button"
          class="composer-btn composer-btn-compact composer-btn-primary"
          data-testid="composer-amend-confirm-keep-draft-btn"
          disabled={effectiveBusy || displayAmendLoading}
          onclick={() => onConfirmAmendTarget(false)}
        >
          保留当前编辑并确认 Amend 新 HEAD
        </button>
        <button
          type="button"
          class="composer-btn composer-btn-compact"
          data-testid="composer-amend-confirm-use-new-message-btn"
          disabled={effectiveBusy || displayAmendLoading}
          onclick={() => onConfirmAmendTarget(true)}
        >
          改用新 HEAD 提交说明并确认
        </button>
      {/if}
      <button
        type="button"
        class="composer-btn composer-btn-compact"
        data-testid="composer-amend-cancel-from-drift-btn"
        disabled={effectiveBusy}
        onclick={onCancelAmend}
      >
        取消 Amend（恢复原稿）
      </button>
    </div>
  </div>
{/if}

<!-- Amend 基准风险、结构与仅改说明提示区 -->
{#if displayAmend && displayAmendBaseline?.isPushedToUpstream && displayAmendBaseline.warningMessage}
  <div
    class="amend-banner amend-banner-warning"
    role="status"
    data-testid="composer-amend-pushed-warning"
    data-upstream-ref={displayAmendBaseline.upstreamRef ?? ''}
  >
    <strong class="amend-banner-title">已推送至上游提示（仅提示，不阻断）</strong>
    <p class="amend-banner-text">{displayAmendBaseline.warningMessage}</p>
  </div>
{/if}

{#if displayAmend && displayAmendBaseline?.commitStructureNote}
  <div
    class="amend-banner amend-banner-info"
    role="status"
    data-testid="composer-amend-structure-note"
    data-commit-structure={displayAmendBaseline.isRootCommit ? 'root' : 'merge'}
    data-parent-count={displayAmendBaseline.parentCount}
  >
    <strong class="amend-banner-title">
      {displayAmendBaseline.isRootCommit ? '根提交 Amend 基准' : '多父合并提交 Amend 基准'}
    </strong>
    <p class="amend-banner-text">{displayAmendBaseline.commitStructureNote}</p>
  </div>
{/if}

{#if isMessageOnlyAmend}
  <p
    class="amend-banner amend-banner-info amend-banner-text"
    role="status"
    data-testid="composer-amend-message-only-note"
  >
    当前无新增暂存变更，将以“仅修改提交说明（Message-only Amend）”方式更新上次提交，文件树内容保持不变。
  </p>
{/if}

{#if sanitizedAmendError !== null}
  <div
    class="amend-banner amend-banner-error"
    role="alert"
    data-testid="composer-amend-error"
    data-error-code={sanitizedAmendError.code}
  >
    <div class="amend-error-row">
      <span>
        <strong>Amend 基准加载失败（[{sanitizedAmendError.code}]）</strong>
        {sanitizedAmendError.message}（原草稿已完整保留）
      </span>
      <button
        type="button"
        class="composer-btn composer-btn-compact"
        data-testid="composer-amend-error-dismiss"
        onclick={onDismissAmendError}
      >
        关闭
      </button>
    </div>
  </div>
{/if}

<style>
  .amend-banner {
    display: flex;
    flex-direction: column;
    flex-shrink: 0;
    gap: var(--space-half);
    padding: var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    font-size: var(--font-size-xs);
  }

  .amend-banner-warning {
    border-color: var(--status-warning-text);
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
  }

  .amend-banner-info {
    border-color: var(--wc-amend-banner-border);
    background: var(--wc-amend-banner-bg);
    color: var(--wc-amend-banner-text);
  }

  .amend-banner-error {
    border-color: var(--status-error-text);
    background: var(--status-error-bg);
    color: var(--status-error-text);
  }

  .amend-banner-title {
    font-size: var(--font-size-xs);
    font-weight: 600;
  }

  .amend-banner-text {
    margin: 0;
    font-size: var(--font-size-xs);
    word-break: break-word;
  }

  .amend-error-row {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
  }

  .amend-drift-actions {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-1);
    margin-top: var(--space-half);
  }

  .composer-btn {
    padding: var(--space-1) var(--space-3);
    border: var(--space-hairline) solid var(--border-strong);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    font-weight: 500;
    cursor: pointer;
    white-space: nowrap;
  }

  .composer-btn:hover:not(:disabled) {
    background: var(--bg-surface-hover);
  }

  .composer-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .composer-btn:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }

  .composer-btn-primary {
    background: var(--accent-primary);
    border-color: var(--accent-primary);
    color: var(--accent-contrast);
  }

  .composer-btn-primary:hover:not(:disabled) {
    background: var(--accent-primary);
    opacity: 0.92;
  }

  .composer-btn-compact {
    padding: var(--space-half) var(--space-2);
  }
</style>
