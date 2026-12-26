<script module lang="ts">
  // 导出 AI 控制栏状态机、动作常量、配置就绪检查、真实 DOM 焦点解析、快捷键匹配与控制器工厂，供父组件与单元测试直接复用
  export {
    AI_GENERATE_ACTION_ID,
    MAX_AI_REQUEST_TERMINALS,
    MAX_SEEN_REQUEST_IDS,
    createAiControlsController,
    defaultAiGenerationTransport,
    detectAiShortcutPlatform,
    evaluateAiConfigurationReadiness,
    formatAiKeyboardEventShortcut,
    getAiErrorGuidance,
    getAiGenerateShortcutLabel,
    invokeAiCancelGeneration,
    invokeAiGenerateCommitMessage,
    invokeCancelOperation,
    invokeCancelRepoAiGenerations,
    invokeClearAiRuntimeConfig,
    invokeSyncAiRuntimeConfig,
    matchesAiGenerateShortcut,
    resolveDomFocusContext,
    sanitizeAiError,
    sanitizeAiErrorMessage,
    type AiCancelErrorCallback,
    type AiCancelErrorContext,
    type AiCancelLifecycleEvent,
    type AiCancelLifecyclePhase,
    type AiCancelRetryResult,
    type AiCancelStatusRecord,
    type AiConfigurationReadiness,
    type AiControlsController,
    type AiControlsControllerSource,
    type AiControlsShortcutResult,
    type AiControlsUiState,
    type AiDraftSnapshot,
    type AiGenerationHandle,
    type AiGenerationOutcome,
    type AiGenerationSkipReason,
    type AiGenerationTransport,
    type AiKeyboardEventLike,
    type AiManuallyEditedFields,
    type AiRuntimeConfigSyncPayload,
    type AiShortcutPlatform,
    type AiStopGenerationResult,
    type AiStreamApplyMode,
    type AiStreamTerminalKind,
    type AiStreamTerminalRecord,
    type DomFocusElementLike,
    type ResolvedDomFocusContext,
    type StartAiGenerationOptions,
    type StartAiGenerationParams,
    type StopAiGenerationOptions,
  } from '$stores/draft.svelte';
</script>

<script lang="ts">
  // Working Copy AI Commit Message 生成控制条：提供默认未配置门控、生成/停止/重新生成按钮状态机、真实 DOM 焦点快捷键联动、换绑销毁清理、流式指示与脱敏错误反馈（a11 / a12）
  import { untrack } from 'svelte';
  import type { AiGenerateCommitRequest, RepoSnapshot } from '$lib/ipc';
  import { actionsStore, type ActionsStore } from '$stores/actions.svelte';
  import {
    createAiControlsController,
    draftStore,
    resolveDomFocusContext,
    sanitizeAiError,
    type AiCancelErrorCallback,
    type AiControlsUiState,
    type AiGenerationTransport,
    type AiShortcutPlatform,
    type AiStreamApplyMode,
    type AiStreamCancelReason,
    type AppError,
    type DraftStore,
  } from '$stores/draft.svelte';

  interface AiControlsProps {
    /** 可注入独立 DraftStore 实例，缺省使用全局 draftStore */
    store?: DraftStore;
    /** 可注入独立 ActionsStore 实例，缺省使用全局 actionsStore（设 null 可关闭动作表联动） */
    actions?: ActionsStore | null;
    /** 当前仓库快照，用于提供 repoId / indexVersion / headOid 及暂存区存在性门控 */
    snapshot?: RepoSnapshot | null;
    /** AI 端点与 API Key 是否已完成配置（默认 false，必须由真实设置与凭据就绪态驱动，绝不静默回退默认外部服务） */
    aiConfigured?: boolean;
    /** 自定义未配置提示文案 */
    aiUnconfiguredReason?: string;
    /** Amend 模式下是否允许在无新增暂存变更时生成（默认 true，且仍需非 Unborn 仓库） */
    allowAmendWithoutStaged?: boolean;
    /** 外部仓库写操作是否处于忙碌态（注意：AI 生成期间不阻塞暂存/取消暂存等工作区操作） */
    isBusy?: boolean;
    /** 平台标识，用于显示 Cmd+Shift+G 或 Ctrl+Shift+G 快捷键提示 */
    platform?: AiShortcutPlatform;
    /** 可注入 AI 生成传输层（缺省使用冻结 IPC 通道与取消命令） */
    transport?: AiGenerationTransport;
    /** 流式写入模式（默认 'preview' 与 Composer 独立预览区一致；可选 'direct' 直接回填并在停止/失败恢复原稿） */
    applyMode?: AiStreamApplyMode;
    /** 当前窗口归属标识（用于多窗口请求隔离，缺省沿用 store.windowId） */
    windowId?: string;
    /** 是否主动在 window 级别绑定快捷键（默认 false，交由 App.svelte 经 actionsStore 统一分发以防双触发） */
    listenGlobalShortcut?: boolean;
    /** 是否禁用组件自身的局部容器键盘监听（在 App.svelte 已提供统一全局快捷键分发入口时建议设为 true，确保单一快捷键入口） */
    disableLocalShortcutListener?: boolean;
    /** 发起生成成功后的回调 */
    onGenerateStart?: (request: AiGenerateCommitRequest) => void;
    /** 触发生成取消时的回调 */
    onGenerateCancel?: (reason: AiStreamCancelReason) => void;
    /** 底层取消命令失败时的可观测回调 */
    onCancelError?: AiCancelErrorCallback;
    /** 未配置时点击「前往 AI 设置」的跳转回调 */
    onOpenAiSettings?: () => void;
  }

  let {
    store,
    actions,
    snapshot,
    aiConfigured = false,
    aiUnconfiguredReason,
    allowAmendWithoutStaged = true,
    isBusy = false,
    platform,
    transport,
    applyMode = 'preview',
    windowId,
    listenGlobalShortcut = false,
    disableLocalShortcutListener = false,
    onGenerateStart,
    onGenerateCancel,
    onCancelError,
    onOpenAiSettings,
  }: AiControlsProps = $props();

  const activeStore = $derived<DraftStore>(store ?? draftStore);
  const activeActions = $derived<ActionsStore | null>(
    actions === undefined ? actionsStore : actions,
  );

  let controlsRootEl = $state<HTMLElement | null>(null);

  const controller = createAiControlsController({
    getStore: () => activeStore,
    getActions: () => activeActions,
    getSnapshot: () => snapshot,
    getAiConfigured: () => aiConfigured,
    getAiUnconfiguredReason: () => aiUnconfiguredReason,
    getAllowAmendWithoutStaged: () => allowAmendWithoutStaged,
    getIsBusy: () => isBusy,
    getPlatform: () => platform,
    getTransport: () => transport,
    getApplyMode: () => applyMode,
    getWindowId: () => windowId,
    onGenerateStart: (request) => onGenerateStart?.(request),
    onGenerateCancel: (reason) => onGenerateCancel?.(reason),
    onCancelError: (identity, err) => onCancelError?.(identity, err),
  });

  // 同步外部仓库快照：切仓、关闭仓库、暂存区 indexVersion 变更或 HEAD OID 漂移时立即触发底层取消与草稿保护
  $effect(() => {
    void activeStore;
    void windowId;
    const nextSnapshot = snapshot;
    untrack(() => {
      controller.syncSnapshot(nextSnapshot);
    });
  });

  // P1-16：换绑 store 或组件卸载销毁时，主动取消并释放旧 store 所属在途 AI 请求
  $effect(() => {
    const boundStore = activeStore;
    return () => {
      untrack(() => {
        void controller.releaseStoreBinding(boundStore, 'disposed');
      });
    };
  });

  // 向统一动作表注册 `composer.ai_generate` 处理器，卸载或切换动作表时立即释放
  $effect(() => {
    void activeActions;
    const unregister = untrack(() => controller.mountActionHandler());
    return () => {
      unregister();
    };
  });

  // P1-17：按真实 DOM 焦点与单一入口策略绑定键盘监听；绝不硬编码 focusScope='composer'，也避免仅绑按钮容器导致 Subject/Body 无响应
  $effect(() => {
    const useGlobal = listenGlobalShortcut;
    const disableLocal = disableLocalShortcutListener;
    const rootEl = controlsRootEl;

    if (!useGlobal && disableLocal) {
      return undefined;
    }

    const handleNativeKeyDown = (event: KeyboardEvent): void => {
      const domFocus = resolveDomFocusContext(
        event.target,
        activeActions?.activeFocusScope ?? 'global',
      );
      void controller.handleKeyDown(event, {
        focusScope: domFocus.focusScope,
        isTextInputFocused: domFocus.isTextInputFocused,
      });
    };

    if (useGlobal && typeof window !== 'undefined') {
      window.addEventListener('keydown', handleNativeKeyDown);
      return () => {
        window.removeEventListener('keydown', handleNativeKeyDown);
      };
    }

    if (rootEl !== null) {
      // 向上查找包含 Subject/Body 输入框与 AI 控制条的最近宿主容器，使 Subject/Body 内按键也可冒泡响应
      const hostEl =
        rootEl.parentElement?.closest<HTMLElement>(
          '[data-testid="composer-slot"], [data-focus-scope="composer"], [data-focus-scope="working_copy"]',
        ) ?? rootEl;
      hostEl.addEventListener('keydown', handleNativeKeyDown);
      return () => {
        hostEl.removeEventListener('keydown', handleNativeKeyDown);
      };
    }

    return undefined;
  });

  const uiState = $derived<AiControlsUiState>(controller.uiState);
  const isGenerating = $derived<boolean>(controller.isGenerating);
  const shortcutLabel = $derived<string>(controller.shortcutLabel);
  const disabledReason = $derived<string | null>(controller.generateDisabledReason);
  const canStartGenerate = $derived<boolean>(controller.canStartGenerate);
  const canRegenerate = $derived<boolean>(controller.canRegenerate);
  const canStop = $derived<boolean>(controller.canStop);
  const sanitizedError = $derived<AppError | null>(controller.sanitizedError);
  const errorGuidance = $derived<string | null>(controller.errorGuidance);
  const sanitizedCancelError = $derived<AppError | null>(
    sanitizeAiError(activeStore.lastCancelError),
  );
  const failedCancelRequestId = $derived<string | null>(
    activeStore.lastCancelErrorRequestId,
  );
  const activeCancelLifecycle = $derived(controller.activeCancelLifecycle);
  const statusText = $derived<string>(controller.statusText);
  const isRepoMismatch = $derived<boolean>(controller.isRepoBindingMismatch);

  const cancelledNote = $derived.by<string | null>(() => {
    if (isRepoMismatch || uiState !== 'cancelled') {
      return null;
    }
    if (activeCancelLifecycle?.phase === 'cancelling') {
      return '本地已丢弃旧流帧并保留原提交草稿，正在等待底层确认取消请求...';
    }
    if (activeCancelLifecycle?.phase === 'cancel_failed') {
      return '本地已停止接收旧流帧并保留原提交草稿，但底层取消命令失败且尚未确认已取消，请点击下方「重试取消」。';
    }
    if (activeStore.cancelledByManualEdit) {
      return '检测到手动编辑，已立即取消 AI 生成并保留您的最新手改内容。';
    }
    switch (activeStore.previewInvalidReason) {
      case 'index_changed':
        return '暂存区已发生变更，旧 AI 生成请求已自动取消，原有提交草稿完整保留。';
      case 'head_changed':
        return '仓库 HEAD 提交已发生变化，旧 AI 生成请求已自动取消，原有提交草稿完整保留。';
      case 'amend_toggled':
        return '已切换 Amend 提交模式，旧 AI 生成请求已自动取消，原有提交草稿完整保留。';
      case 'committed':
        return '提交已完成，旧 AI 生成请求已自动终止。';
      case 'repo_switch':
        return '仓库上下文已切换，旧 AI 生成请求已自动取消。';
      default:
        return '已停止本次 AI 生成，发起前的原提交草稿已完整保留。';
    }
  });

  const invalidatedNote = $derived.by<string | null>(() => {
    if (isRepoMismatch || uiState !== 'completed' || !activeStore.previewInvalidated) {
      return null;
    }
    switch (activeStore.previewInvalidReason) {
      case 'index_changed':
        return '暂存区内容已更新，当前预览已失效，请点击「重新生成」获取最新提交信息。';
      case 'head_changed':
        return '仓库 HEAD 提交已更新，当前预览已失效，请点击「重新生成」获取最新提交信息。';
      case 'amend_toggled':
        return '提交模式（Amend）已变化，当前预览已失效，请点击「重新生成」。';
      case 'manual_edit':
        return '草稿已手动修改，旧 AI 预览已失效且不会覆盖您的内容。';
      default:
        return '当前 AI 预览已失效，请点击「重新生成」。';
    }
  });

  const showUnconfiguredHint = $derived<boolean>(!aiConfigured);
  const isDegradedOptional = $derived<boolean>(
    !aiConfigured && !isGenerating && uiState !== 'completed',
  );
  const isCompactUnconfigured = $derived<boolean>(
    isDegradedOptional && showUnconfiguredHint,
  );
  // 紧凑未配置态下若处于取消或失败终态，将状态胶囊移至独立行，避免在 280px 窄栏中与操作按钮及「前往 AI 设置」横向互挤或覆盖
  const hasCompactSecondaryStatus = $derived<boolean>(
    isCompactUnconfigured && (uiState === 'cancelled' || uiState === 'error'),
  );
  const unconfiguredHintText = $derived<string>(
    aiUnconfiguredReason && aiUnconfiguredReason.trim().length > 0
      ? aiUnconfiguredReason.trim()
      : 'AI 提交说明为可选功能，尚未配置接口或 API Key，不影响常规手工输入与提交',
  );
  const showDisabledHint = $derived<boolean>(
    aiConfigured && !isGenerating && disabledReason !== null,
  );

  function handleGenerateClick(): void {
    void controller.triggerGenerate({ focusScope: 'composer', isTextInputFocused: false });
  }

  function handleRegenerateClick(): void {
    controller.regenerate();
  }

  function handleStopClick(): void {
    void controller.stop('user_cancel');
  }

  function handleRetryCancelClick(targetRequestId: string | null): void {
    if (targetRequestId !== null && targetRequestId.trim().length > 0) {
      void activeStore.retryCancelAiGeneration(targetRequestId.trim());
      return;
    }
    void activeStore.retryCancelAiGeneration();
  }
</script>

<section
  {@attach (node) => { controlsRootEl = node; return () => { controlsRootEl = null; }; }}
  class={[
    'ai-controls',
    isDegradedOptional && 'ai-controls-degraded',
    isCompactUnconfigured && 'ai-controls-compact',
  ]}
  data-focus-scope="composer"
  data-testid="ai-controls-root"
  data-ui-state={uiState}
  data-generating={isGenerating ? 'true' : 'false'}
  data-ai-configured={aiConfigured ? 'true' : 'false'}
  data-ai-degraded={isDegradedOptional ? 'true' : 'false'}
  data-ai-compact={isCompactUnconfigured ? 'true' : 'false'}
  data-commit-mode={activeStore.commitMode}
  data-cancel-phase={activeCancelLifecycle?.phase ?? 'none'}
  aria-label="AI 提交信息生成控制条"
>
  <div class={['ai-controls-bar', isCompactUnconfigured && 'ai-controls-bar-compact']}>
    <div class="ai-controls-actions" role="group" aria-label="AI 生成操作">
      <span class="ai-optional-badge" data-testid="ai-controls-optional-badge">
        AI 草稿（可选）
      </span>
      {#if uiState === 'idle'}
        <button
          type="button"
          class={[
            'ai-btn',
            aiConfigured && 'ai-btn-primary',
            isCompactUnconfigured && 'ai-btn-compact',
          ]}
          data-testid="ai-controls-generate-button"
          disabled={!canStartGenerate}
          aria-disabled={!canStartGenerate ? 'true' : undefined}
          title={disabledReason ?? `使用 AI 生成提交信息 (${shortcutLabel})`}
          onclick={handleGenerateClick}
        >
          <span>AI 生成</span>
          <kbd class="shortcut-badge" data-testid="ai-controls-shortcut-hint">{shortcutLabel}</kbd>
        </button>
      {:else if uiState === 'generating'}
        <button
          type="button"
          class="ai-btn ai-btn-danger"
          data-testid="ai-controls-stop-button"
          disabled={!canStop}
          aria-disabled={!canStop ? 'true' : undefined}
          title="立即停止当前 AI 生成并恢复原草稿"
          onclick={handleStopClick}
        >
          停止
        </button>
        <button
          type="button"
          class="ai-btn"
          data-testid="ai-controls-regenerate-button"
          disabled={!canRegenerate}
          aria-disabled={!canRegenerate ? 'true' : undefined}
          title={disabledReason ?? '取消当前请求并重新生成提交信息'}
          onclick={handleRegenerateClick}
        >
          重新生成
        </button>
      {:else}
        <button
          type="button"
          class="ai-btn ai-btn-primary"
          data-testid="ai-controls-regenerate-button"
          disabled={!canRegenerate}
          aria-disabled={!canRegenerate ? 'true' : undefined}
          title={disabledReason ?? `重新生成提交信息 (${shortcutLabel})`}
          onclick={handleRegenerateClick}
        >
          <span>重新生成</span>
          <kbd class="shortcut-badge" data-testid="ai-controls-shortcut-hint">{shortcutLabel}</kbd>
        </button>
      {/if}
    </div>

    {#if isCompactUnconfigured}
      <div
        class="ai-inline-unconfigured"
        role="status"
        data-testid="ai-controls-unconfigured-hint"
        title={unconfiguredHintText}
      >
        <span class="ai-inline-unconfigured-text">{unconfiguredHintText}</span>
        {#if onOpenAiSettings}
          <button
            type="button"
            class="ai-btn ai-btn-compact"
            data-testid="ai-controls-open-settings-button"
            onclick={() => onOpenAiSettings?.()}
          >
            前往 AI 设置
          </button>
        {/if}
      </div>
    {/if}

    {#if !isCompactUnconfigured}
      <div class="ai-controls-status" aria-live="polite">
        {#if isGenerating}
          <span
            class="status-pill status-pill-info"
            role="status"
            aria-busy="true"
            data-testid="ai-controls-streaming-indicator"
          >
            <span class="streaming-dot" aria-hidden="true"></span>
            <span>{statusText}</span>
          </span>
        {:else if uiState === 'completed'}
          <span
            class={[
              'status-pill',
              activeStore.previewInvalidated ? 'status-pill-warning' : 'status-pill-success',
            ]}
            role="status"
            data-testid="ai-controls-status-badge"
          >
            {statusText}
          </span>
        {:else if uiState === 'cancelled'}
          <span
            class="status-pill status-pill-warning"
            role="status"
            data-testid="ai-controls-status-badge"
          >
            {statusText}
          </span>
        {:else if uiState === 'error'}
          <span
            class="status-pill status-pill-error"
            role="status"
            data-testid="ai-controls-status-badge"
          >
            {statusText}
          </span>
        {/if}
      </div>
    {/if}
  </div>

  {#if hasCompactSecondaryStatus}
    <div
      class="ai-controls-status ai-controls-status-row"
      aria-live="polite"
      data-testid="ai-controls-compact-status-row"
    >
      {#if uiState === 'cancelled'}
        <span
          class="status-pill status-pill-warning"
          role="status"
          data-testid="ai-controls-status-badge"
        >
          {statusText}
        </span>
      {:else if uiState === 'error'}
        <span
          class="status-pill status-pill-error"
          role="status"
          data-testid="ai-controls-status-badge"
        >
          {statusText}
        </span>
      {/if}
    </div>
  {/if}

  {#if isGenerating}
    <p class="ai-hint ai-hint-info" data-testid="ai-controls-nonblocking-hint">
      生成期间不阻塞暂存或取消暂存文件；您也可以直接手动编辑标题/正文接管输入。
    </p>
  {/if}

  {#if showUnconfiguredHint && !isCompactUnconfigured}
    <div class="ai-hint-row ai-hint-degraded" role="status" data-testid="ai-controls-unconfigured-hint">
      <span>{unconfiguredHintText}</span>
      {#if onOpenAiSettings}
        <button
          type="button"
          class="ai-btn ai-btn-compact"
          data-testid="ai-controls-open-settings-button"
          onclick={() => onOpenAiSettings?.()}
        >
          前往 AI 设置
        </button>
      {/if}
    </div>
  {:else if showDisabledHint}
    <p class="ai-hint" data-testid="ai-controls-disabled-hint">
      {disabledReason}
    </p>
  {/if}

  {#if cancelledNote}
    <p class="ai-hint ai-hint-warning" role="status" data-testid="ai-controls-cancelled-note">
      {cancelledNote}
    </p>
  {/if}

  {#if invalidatedNote}
    <p class="ai-hint ai-hint-warning" role="status" data-testid="ai-controls-invalidated-note">
      {invalidatedNote}
    </p>
  {/if}

  {#if !isRepoMismatch && sanitizedCancelError !== null}
    <div
      class="ai-hint-row ai-hint-warning"
      role="status"
      data-testid="ai-controls-cancel-error"
      data-error-code={sanitizedCancelError.code}
      data-cancel-request-id={failedCancelRequestId ?? ''}
    >
      <span>底层取消失败（[{sanitizedCancelError.code}] {sanitizedCancelError.message}）</span>
      <button
        type="button"
        class="ai-btn ai-btn-compact"
        data-testid="ai-controls-retry-cancel-button"
        onclick={() => handleRetryCancelClick(failedCancelRequestId)}
      >
        重试取消
      </button>
    </div>
  {/if}

  {#if !isRepoMismatch && uiState === 'error' && sanitizedError !== null}
    <div
      class="ai-error-banner"
      role="alert"
      aria-live="assertive"
      data-testid="ai-controls-error"
      data-error-code={sanitizedError.code}
    >
      <strong class="ai-error-code">[{sanitizedError.code}]</strong>
      <span class="ai-error-message" data-testid="ai-controls-error-message">
        {errorGuidance ?? sanitizedError.message}
      </span>
      <span class="ai-error-preserved">（原有提交草稿已完整保留）</span>
      {#if errorGuidance !== null && onOpenAiSettings}
        <button
          type="button"
          class="ai-btn ai-btn-compact"
          data-testid="ai-controls-error-open-settings-button"
          onclick={() => onOpenAiSettings?.()}
        >
          前往 AI 设置
        </button>
      {/if}
    </div>
  {/if}
</section>

<style>
  .ai-controls {
    container-type: inline-size;
    container-name: wc-ai-controls;
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
    min-width: 0;
    max-height: var(--wc-ai-slot-max-height);
    overflow-x: hidden;
    overflow-y: auto;
    overscroll-behavior: contain;
    box-sizing: border-box;
    padding: var(--wc-ai-bar-pad-y) var(--wc-ai-bar-pad-x);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-md);
    background: var(--bg-surface);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    line-height: var(--line-height-base);
    user-select: none;
    -webkit-user-select: none;
  }

  .ai-controls-degraded {
    background: var(--wc-ai-degraded-bg);
    border-color: var(--wc-ai-degraded-border);
    color: var(--wc-ai-degraded-text);
  }

  .ai-optional-badge {
    padding: 0 var(--space-1-5);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-pill);
    background: var(--bg-panel);
    color: var(--text-muted);
    font-size: var(--font-size-xs);
    font-weight: 500;
    white-space: nowrap;
  }

  .ai-controls-bar {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-1-5);
    flex-shrink: 0;
    min-width: 0;
  }

  .ai-controls-bar-compact {
    flex-wrap: nowrap;
    gap: var(--space-1-5);
  }

  .ai-controls-actions,
  .ai-controls-status {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-1);
    flex-shrink: 0;
  }

  .ai-controls-status-row {
    width: 100%;
    min-width: 0;
  }

  .ai-controls-compact .ai-controls-actions {
    flex-wrap: nowrap;
  }

  .ai-inline-unconfigured {
    flex: 1 1 0%;
    min-width: 0;
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-1-5);
    color: var(--wc-ai-degraded-text);
    font-size: var(--font-size-xs);
  }

  .ai-inline-unconfigured .ai-btn {
    flex-shrink: 0;
  }

  .ai-inline-unconfigured-text {
    flex: 1 1 0%;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .ai-btn {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1);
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

  .ai-btn:hover:not(:disabled) {
    background: var(--bg-surface-hover);
  }

  .ai-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .ai-btn:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }

  .ai-btn-primary {
    background: var(--accent-primary);
    border-color: var(--accent-primary);
    color: var(--accent-contrast);
  }

  .ai-btn-primary:hover:not(:disabled) {
    background: var(--accent-primary);
    opacity: 0.92;
  }

  .ai-btn-danger {
    background: var(--status-error-bg);
    border-color: var(--status-error-text);
    color: var(--status-error-text);
  }

  .ai-btn-danger:hover:not(:disabled) {
    opacity: 0.9;
  }

  .ai-btn-compact {
    padding: var(--space-half) var(--space-2);
  }

  .shortcut-badge {
    padding: 0 var(--space-1);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    color: var(--text-secondary);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    font-weight: 500;
  }

  .ai-btn-primary .shortcut-badge {
    border-color: var(--accent-contrast);
    background: var(--accent-primary);
    color: var(--accent-contrast);
  }

  .status-pill {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1);
    padding: var(--space-half) var(--space-2);
    border-radius: var(--radius-pill);
    font-size: var(--font-size-xs);
    font-weight: 600;
  }

  .status-pill-info {
    background: var(--bg-selected);
    color: var(--accent-primary);
  }

  .status-pill-success {
    background: var(--status-success-bg);
    color: var(--status-success-text);
  }

  .status-pill-warning {
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
  }

  .status-pill-error {
    background: var(--status-error-bg);
    color: var(--status-error-text);
  }

  .streaming-dot {
    display: inline-block;
    width: var(--space-1);
    height: var(--space-1);
    border-radius: var(--radius-pill);
    background: var(--accent-primary);
  }

  .ai-hint {
    margin: 0;
    flex-shrink: 0;
    padding: var(--space-1) var(--space-2);
    border-radius: var(--radius-sm);
    background: var(--bg-panel);
    color: var(--text-muted);
    font-size: var(--font-size-xs);
  }

  .ai-hint-info {
    background: var(--bg-selected);
    color: var(--text-secondary);
  }

  .ai-hint-warning {
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
  }

  .ai-hint-degraded {
    background: transparent;
    color: var(--wc-ai-degraded-text);
  }

  /* 禁止包含操作按钮的提示行与错误横幅被 Flex 压缩，统一由外层 .ai-controls 承担限高滚动（P1-03 / P2-11） */
  .ai-hint-row {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    flex: 0 0 auto;
    flex-shrink: 0;
    min-height: var(--control-height-sm);
    padding: var(--space-1) var(--space-2);
    border-radius: var(--radius-sm);
    font-size: var(--font-size-xs);
    word-break: break-word;
    box-sizing: border-box;
  }

  .ai-error-banner {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-1);
    flex: 0 0 auto;
    flex-shrink: 0;
    min-height: var(--control-height-sm);
    padding: var(--space-1) var(--space-2);
    border: var(--space-hairline) solid var(--status-error-text);
    border-radius: var(--radius-sm);
    background: var(--status-error-bg);
    color: var(--status-error-text);
    font-size: var(--font-size-xs);
    word-break: break-word;
    box-sizing: border-box;
  }

  .ai-hint-row .ai-btn,
  .ai-error-banner .ai-btn {
    flex-shrink: 0;
  }

  .ai-error-code {
    font-family: var(--font-mono);
    font-weight: 600;
  }

  .ai-error-message {
    font-family: var(--font-mono);
  }

  .ai-error-preserved {
    font-weight: 600;
  }
</style>
