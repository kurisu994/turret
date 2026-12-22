<script module lang="ts">
  // 导出 AI 设置默认常量、边界常量、纯校验函数与表单控制器，供父组件与单元测试直接复用
  export {
    DEFAULT_AI_CHAR_BUDGET,
    DEFAULT_AI_SETTINGS,
    DEFAULT_RECENT_TITLE_LIMIT,
    MAX_AI_CHAR_BUDGET,
    MAX_RECENT_TITLE_LIMIT,
    MIN_AI_CHAR_BUDGET,
    MIN_RECENT_TITLE_LIMIT,
    createAiSettingsFormController,
    isLoopbackHostname,
    parseStrictIntegerInput,
    validateAiSettings,
    validateApiKeyInput,
    validateBaseUrl,
    validateCharBudget,
    validateModel,
    validateRecentTitleLimit,
    validateSystemPrompt,
    type AiSettingsField,
    type AiSettingsFormController,
    type AiSettingsState,
    type AiValidationErrors,
    type ApiKeyActionResult,
    type PersistedAiSettings,
    type SettingsFeedbackState,
    type ValidateBaseUrlOptions,
  } from '$stores/settings.svelte';
</script>

<script lang="ts">
  // AI 提交信息生成设置面板：配置 OpenAI 兼容端点、模型、Prompt、预算与近期标题，严格做到 API Key 零明文回显（a10 / Q10）
  import { untrack } from 'svelte';
  import {
    DEFAULT_AI_CHAR_BUDGET,
    DEFAULT_RECENT_TITLE_LIMIT,
    MAX_AI_CHAR_BUDGET,
    MAX_RECENT_TITLE_LIMIT,
    MIN_AI_CHAR_BUDGET,
    MIN_RECENT_TITLE_LIMIT,
    createAiSettingsFormController,
    settingsStore,
    type AiSettingsState,
    type SettingsStore,
  } from '$stores/settings.svelte';

  interface AiSettingsProps {
    /** 绑定的设置 Store 实例（省略时默认使用全局 settingsStore） */
    store?: SettingsStore;
    /** 客户端挂载后若 Store 尚未加载，是否自动触发一次 load()（仅查 hasApiKey 状态，不读明文） */
    autoLoad?: boolean;
    /** 表单控件 ID 前缀（避免多实例挂载时 ID 冲突） */
    idPrefix?: string;
    /** 非敏感 AI 配置保存成功回调 */
    onSaved?: (settings: AiSettingsState) => void;
    /** 重置默认 AI 配置成功回调 */
    onReset?: (settings: AiSettingsState) => void;
    /** API Key 配置状态变更回调（仅传递布尔状态，绝不传递密钥） */
    onApiKeyChange?: (configured: boolean) => void;
  }

  let {
    store = settingsStore,
    autoLoad = true,
    idPrefix = 'settings-ai',
    onSaved,
    onReset,
    onApiKeyChange,
  }: AiSettingsProps = $props();

  const form = createAiSettingsFormController(() => store);

  const baseUrlInputId = $derived(`${idPrefix}-base-url`);
  const baseUrlHintId = $derived(`${idPrefix}-base-url-hint`);
  const baseUrlErrorId = $derived(`${idPrefix}-base-url-error`);
  const apiKeyInputId = $derived(`${idPrefix}-api-key`);
  const apiKeyHintId = $derived(`${idPrefix}-api-key-hint`);
  const apiKeyErrorId = $derived(`${idPrefix}-api-key-error`);
  const modelInputId = $derived(`${idPrefix}-model`);
  const modelErrorId = $derived(`${idPrefix}-model-error`);
  const systemPromptInputId = $derived(`${idPrefix}-system-prompt`);
  const systemPromptErrorId = $derived(`${idPrefix}-system-prompt-error`);
  const charBudgetInputId = $derived(`${idPrefix}-char-budget`);
  const charBudgetHintId = $derived(`${idPrefix}-char-budget-hint`);
  const charBudgetErrorId = $derived(`${idPrefix}-char-budget-error`);
  const includeRecentTitlesInputId = $derived(`${idPrefix}-include-recent-titles`);
  const recentTitleLimitInputId = $derived(`${idPrefix}-recent-title-limit`);
  const recentTitleLimitHintId = $derived(`${idPrefix}-recent-title-limit-hint`);
  const recentTitleLimitErrorId = $derived(`${idPrefix}-recent-title-limit-error`);

  const hasConfigErrors = $derived<boolean>(
    Boolean(
      form.errors.baseUrl ||
        form.errors.model ||
        form.errors.systemPrompt ||
        form.errors.charBudget ||
        form.errors.includeRecentTitles ||
        form.errors.recentTitleLimit,
    ),
  );

  // Store 切换时清空本地草稿，首次挂载按需查询配置状态（untrack 避免 isBusy 变化重复触发）
  let lastBoundStore: SettingsStore | null = null;
  $effect(() => {
    const activeStore = store;
    const shouldLoad = autoLoad;
    if (lastBoundStore !== null && lastBoundStore !== activeStore) {
      untrack(() => {
        form.clearAllDrafts();
      });
    }
    lastBoundStore = activeStore;

    if (shouldLoad) {
      const needsLoad = untrack(() => !activeStore.isLoaded && !activeStore.isBusy);
      if (needsLoad) {
        void activeStore.load();
      }
    }
  });

  // 组件卸载时强制擦除本地草稿（含未保存的 API Key 输入草稿）
  $effect(() => {
    return () => {
      form.clearAllDrafts();
    };
  });

  function handleSubmitConfig(event: SubmitEvent): void {
    event.preventDefault();
    const result = form.submitConfig();
    if (result.ok) {
      onSaved?.({ ...store.ai });
    }
  }

  async function handleSaveApiKey(): Promise<void> {
    if (store.isKeyOperationPending) {
      return;
    }
    const result = await form.submitApiKey();
    if (result.ok) {
      onApiKeyChange?.(result.configured);
    }
  }

  async function handleClearApiKey(): Promise<void> {
    if (store.isKeyOperationPending || !form.apiKeyConfigured) {
      return;
    }
    const result = await form.clearApiKey();
    if (result.ok) {
      onApiKeyChange?.(result.configured);
    }
  }

  function handleApiKeyKeyDown(event: KeyboardEvent): void {
    if (event.key === 'Enter') {
      event.preventDefault();
      void handleSaveApiKey();
    }
  }

  function handleResetDefaults(): void {
    const result = form.resetToDefaults();
    if (result.ok) {
      onReset?.({ ...store.ai });
    }
  }
</script>

<section
  class="settings-panel"
  data-testid="ai-settings-panel"
  data-api-key-configured={form.apiKeyConfigured ? 'true' : 'false'}
  data-dirty={form.isDirty ? 'true' : 'false'}
  data-has-errors={hasConfigErrors ? 'true' : 'false'}
  aria-label="AI 设置"
>
  <header class="panel-header">
    <h2 class="panel-title">AI Commit 设置</h2>
    <p class="panel-subtitle">
      配置 OpenAI 兼容接口参数与上下文预算；API Key 仅保存至系统凭据库，绝不写入本地配置文件或回显明文。
    </p>
  </header>

  <form
    class="settings-form"
    data-testid="ai-settings-form"
    novalidate
    onsubmit={handleSubmitConfig}
  >
    <div class="field-group">
      <label class="field-label" for={baseUrlInputId}>Base URL</label>
      <input
        id={baseUrlInputId}
        type="text"
        inputmode="url"
        class={['field-input', form.errors.baseUrl && 'field-input-error']}
        data-testid="ai-base-url-input"
        value={form.baseUrl}
        placeholder="https://api.openai.com/v1"
        spellcheck="false"
        autocomplete="off"
        aria-invalid={form.errors.baseUrl ? 'true' : undefined}
        aria-describedby={form.errors.baseUrl ? baseUrlErrorId : baseUrlHintId}
        oninput={(event) => form.setBaseUrl(event.currentTarget.value)}
      />
      <p id={baseUrlHintId} class="field-hint" data-testid="ai-base-url-hint">
        默认要求 <code>https://</code> 端点（本地回环 <code>localhost</code> /
        <code>127.0.0.0/8</code> / <code>[::1]</code> 支持 <code>http://</code>），自动兼容末尾
        <code>/</code> 与 <code>/v1</code>；禁止携带查询参数、片段或内嵌凭据。
      </p>
      {#if form.errors.baseUrl}
        <p
          id={baseUrlErrorId}
          class="field-error"
          role="alert"
          data-testid="ai-base-url-error"
        >
          {form.errors.baseUrl}
        </p>
      {/if}
    </div>

    <!-- API Key 专用安全区：仅展示配置状态徽标，不设 name 以避免随表单序列化，保存后立即清空输入框 -->
    <div
      class="api-key-card"
      role="group"
      data-testid="ai-api-key-section"
      aria-label="API Key 系统凭据管理"
    >
      <div class="api-key-header">
        <label class="field-label" for={apiKeyInputId}>API Key</label>
        <span
          class={[
            'status-badge',
            form.apiKeyUnavailable
              ? 'status-badge-unavailable'
              : form.apiKeyConfigured
                ? 'status-badge-configured'
                : 'status-badge-unconfigured',
          ]}
          data-testid="ai-api-key-status"
          data-configured={form.apiKeyConfigured ? 'true' : 'false'}
          data-unavailable={form.apiKeyUnavailable ? 'true' : 'false'}
        >
          {form.apiKeyUnavailable
            ? '凭据库未接入'
            : form.apiKeyConfigured
              ? '已配置'
              : '未配置'}
        </span>
      </div>

      <div class="api-key-controls">
        <input
          id={apiKeyInputId}
          type="password"
          autocomplete="off"
          spellcheck="false"
          class={['field-input api-key-input', form.apiKeyError && 'field-input-error']}
          data-testid="ai-api-key-input"
          value={form.apiKeyDraft}
          placeholder={form.apiKeyUnavailable
            ? '当前环境尚未接入系统凭据库，无法保存 API Key'
            : form.apiKeyConfigured
              ? '已保存于系统凭据库，输入新密钥可覆盖（绝不回显明文）'
              : '输入 API Key 并点击「保存密钥」'}
          aria-invalid={form.apiKeyError ? 'true' : undefined}
          aria-describedby={form.apiKeyError ? apiKeyErrorId : apiKeyHintId}
          disabled={store.isKeyOperationPending}
          oninput={(event) => form.setApiKeyDraft(event.currentTarget.value)}
          onkeydown={handleApiKeyKeyDown}
        />

        <div class="api-key-buttons">
          <button
            type="button"
            class="btn btn-primary"
            data-testid="ai-api-key-save-button"
            disabled={store.isKeyOperationPending}
            onclick={() => void handleSaveApiKey()}
          >
            {store.isKeyOperationPending ? '处理中...' : '保存密钥'}
          </button>
          <button
            type="button"
            class="btn btn-danger"
            data-testid="ai-api-key-clear-button"
            disabled={!form.apiKeyConfigured || store.isKeyOperationPending}
            onclick={() => void handleClearApiKey()}
          >
            清除密钥
          </button>
        </div>
      </div>

      <p id={apiKeyHintId} class="field-hint" data-testid="ai-api-key-hint">
        密钥仅写入操作系统 Keychain / Credential Manager；保存成功后输入框立即清空，重新打开设置页仅显示配置状态，零明文回显。
      </p>

      {#if store.endpointBindingRequired}
        <p
          class="field-error"
          role="alert"
          data-testid="ai-api-key-binding-required-warning"
        >
          已保存的 API Key 尚未绑定 AI 端点，已阻断自动同步与 AI 生成（绝不静默回落默认端点）。请核对上方 Base URL 并重新保存 API Key 以建立端点绑定。
        </p>
      {:else if store.endpointBindingMismatch}
        <p
          class="field-error"
          role="alert"
          data-testid="ai-api-key-binding-mismatch-warning"
        >
          当前 AI Base URL 与已保存凭据绑定的端点不一致，请重新保存对应端点的 API Key 后再生成。
        </p>
      {/if}

      {#if form.apiKeyError}
        <p
          id={apiKeyErrorId}
          class="field-error"
          role="alert"
          data-testid="ai-api-key-error"
        >
          {form.apiKeyError}
        </p>
      {/if}

      {#if form.apiKeyFeedback && !form.apiKeyError}
        <p
          class={[
            'feedback-banner',
            form.apiKeyFeedback.kind === 'success' ? 'feedback-success' : 'feedback-error',
          ]}
          role={form.apiKeyFeedback.kind === 'error' ? 'alert' : 'status'}
          data-testid="ai-api-key-feedback"
          data-feedback-kind={form.apiKeyFeedback.kind}
        >
          {form.apiKeyFeedback.message}
        </p>
      {/if}
    </div>

    <div class="field-group">
      <label class="field-label" for={modelInputId}>Model</label>
      <input
        id={modelInputId}
        type="text"
        class={['field-input', form.errors.model && 'field-input-error']}
        data-testid="ai-model-input"
        value={form.model}
        placeholder="例如 gpt-4o-mini、claude-3-5-sonnet 或 deepseek-chat"
        spellcheck="false"
        autocomplete="off"
        aria-invalid={form.errors.model ? 'true' : undefined}
        aria-describedby={form.errors.model ? modelErrorId : undefined}
        oninput={(event) => form.setModel(event.currentTarget.value)}
      />
      {#if form.errors.model}
        <p
          id={modelErrorId}
          class="field-error"
          role="alert"
          data-testid="ai-model-error"
        >
          {form.errors.model}
        </p>
      {/if}
    </div>

    <div class="field-group">
      <label class="field-label" for={systemPromptInputId}>System Prompt</label>
      <textarea
        id={systemPromptInputId}
        rows={4}
        class={['field-textarea', form.errors.systemPrompt && 'field-input-error']}
        data-testid="ai-system-prompt-input"
        value={form.systemPrompt}
        placeholder="自定义提交信息生成规则与风格提示..."
        aria-invalid={form.errors.systemPrompt ? 'true' : undefined}
        aria-describedby={form.errors.systemPrompt ? systemPromptErrorId : undefined}
        oninput={(event) => form.setSystemPrompt(event.currentTarget.value)}
      ></textarea>
      {#if form.errors.systemPrompt}
        <p
          id={systemPromptErrorId}
          class="field-error"
          role="alert"
          data-testid="ai-system-prompt-error"
        >
          {form.errors.systemPrompt}
        </p>
      {/if}
    </div>

    <div class="field-group">
      <label class="field-label" for={charBudgetInputId}>上下文字符预算上限</label>
      <input
        id={charBudgetInputId}
        type="number"
        min={MIN_AI_CHAR_BUDGET}
        max={MAX_AI_CHAR_BUDGET}
        step={500}
        class={['field-input', form.errors.charBudget && 'field-input-error']}
        data-testid="ai-char-budget-input"
        value={form.charBudgetText}
        aria-invalid={form.errors.charBudget ? 'true' : undefined}
        aria-describedby={form.errors.charBudget ? charBudgetErrorId : charBudgetHintId}
        oninput={(event) => form.setCharBudgetText(event.currentTarget.value)}
      />
      <p id={charBudgetHintId} class="field-hint" data-testid="ai-char-budget-hint">
        控制单次发送给 AI 的暂存 Diff 字符上限，有效范围 {MIN_AI_CHAR_BUDGET} – {MAX_AI_CHAR_BUDGET}（默认
        {DEFAULT_AI_CHAR_BUDGET}）。
      </p>
      {#if form.errors.charBudget}
        <p
          id={charBudgetErrorId}
          class="field-error"
          role="alert"
          data-testid="ai-char-budget-error"
        >
          {form.errors.charBudget}
        </p>
      {/if}
    </div>

    <div class="recent-titles-card" data-testid="ai-recent-titles-section">
      <div class="checkbox-row">
        <input
          id={includeRecentTitlesInputId}
          type="checkbox"
          class="field-checkbox"
          data-testid="ai-include-recent-titles-toggle"
          checked={form.includeRecentTitles}
          onchange={(event) => form.setIncludeRecentTitles(event.currentTarget.checked)}
        />
        <label class="checkbox-label" for={includeRecentTitlesInputId}>
          附带当前仓库近期提交标题作为风格参考
        </label>
      </div>

      <div class="field-group">
        <label class="field-label" for={recentTitleLimitInputId}>近期提交标题条数</label>
        <input
          id={recentTitleLimitInputId}
          type="number"
          min={MIN_RECENT_TITLE_LIMIT}
          max={MAX_RECENT_TITLE_LIMIT}
          step={1}
          class={['field-input', form.errors.recentTitleLimit && 'field-input-error']}
          data-testid="ai-recent-title-limit-input"
          value={form.recentTitleLimitText}
          aria-invalid={form.errors.recentTitleLimit ? 'true' : undefined}
          aria-describedby={form.errors.recentTitleLimit
            ? recentTitleLimitErrorId
            : recentTitleLimitHintId}
          oninput={(event) => form.setRecentTitleLimitText(event.currentTarget.value)}
        />
        <p
          id={recentTitleLimitHintId}
          class="field-hint"
          data-testid="ai-recent-title-limit-hint"
        >
          有效范围 {MIN_RECENT_TITLE_LIMIT} – {MAX_RECENT_TITLE_LIMIT} 条（默认
          {DEFAULT_RECENT_TITLE_LIMIT} 条）。
        </p>
        {#if form.errors.recentTitleLimit}
          <p
            id={recentTitleLimitErrorId}
            class="field-error"
            role="alert"
            data-testid="ai-recent-title-limit-error"
          >
            {form.errors.recentTitleLimit}
          </p>
        {/if}
      </div>
    </div>

    {#if store.storageError}
      <p
        class="feedback-banner feedback-error"
        role="alert"
        data-testid="ai-storage-error"
      >
        {store.storageError}
      </p>
    {/if}

    {#if form.feedback && !(form.feedback.kind === 'error' && store.storageError && form.feedback.message === store.storageError)}
      <p
        class={[
          'feedback-banner',
          form.feedback.kind === 'success' ? 'feedback-success' : 'feedback-error',
        ]}
        role={form.feedback.kind === 'error' ? 'alert' : 'status'}
        data-testid="ai-settings-feedback"
        data-feedback-kind={form.feedback.kind}
      >
        {form.feedback.message}
      </p>
    {/if}

    <div class="form-actions">
      <button
        type="button"
        class="btn btn-secondary"
        data-testid="ai-reset-button"
        disabled={store.isBusy}
        onclick={handleResetDefaults}
      >
        重置默认
      </button>
      <button
        type="submit"
        class="btn btn-primary"
        data-testid="ai-save-button"
        disabled={store.isBusy}
      >
        保存 AI 配置
      </button>
    </div>
  </form>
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

  .panel-title {
    margin: 0;
    font-size: var(--font-size-md);
    font-weight: 600;
    color: var(--text-primary);
  }

  .panel-subtitle {
    margin: 0;
    font-size: var(--font-size-sm);
    color: var(--text-secondary);
  }

  .settings-form {
    display: flex;
    flex-direction: column;
    gap: var(--space-3);
  }

  .field-group {
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
  }

  .field-label {
    font-size: var(--font-size-sm);
    font-weight: 600;
    color: var(--text-primary);
  }

  .field-input,
  .field-textarea {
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

  .field-textarea {
    font-family: var(--font-sans);
    resize: vertical;
  }

  .field-input:focus,
  .field-textarea:focus {
    outline: none;
    border-color: var(--accent-primary);
    box-shadow: var(--focus-ring);
  }

  .field-input-error {
    border-color: var(--status-error-text);
  }

  .field-hint {
    margin: 0;
    font-size: var(--font-size-xs);
    color: var(--text-muted);
  }

  .field-hint code {
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    color: var(--text-secondary);
  }

  .field-error {
    margin: 0;
    padding: var(--space-1) var(--space-2);
    border-radius: var(--radius-sm);
    background: var(--status-error-bg);
    color: var(--status-error-text);
    font-size: var(--font-size-xs);
  }

  .api-key-card,
  .recent-titles-card {
    display: flex;
    flex-direction: column;
    gap: var(--space-2);
    padding: var(--space-2) var(--space-3);
    background: var(--bg-surface);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-md);
  }

  .api-key-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
  }

  .status-badge {
    display: inline-flex;
    align-items: center;
    padding: var(--space-half) var(--space-2);
    border-radius: var(--radius-pill);
    font-size: var(--font-size-xs);
    font-weight: 600;
  }

  .status-badge-configured {
    background: var(--status-success-bg);
    color: var(--status-success-text);
  }

  .status-badge-unconfigured {
    background: var(--bg-surface-hover);
    color: var(--text-muted);
  }

  .status-badge-unavailable {
    background: var(--status-error-bg);
    color: var(--status-error-text);
  }

  .api-key-controls {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-2);
  }

  .api-key-input {
    flex: 1;
    min-width: 0;
  }

  .api-key-buttons {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1);
    flex-shrink: 0;
  }

  .checkbox-row {
    display: flex;
    align-items: center;
    gap: var(--space-2);
  }

  .field-checkbox {
    margin: 0;
    cursor: pointer;
  }

  .checkbox-label {
    font-size: var(--font-size-sm);
    color: var(--text-primary);
    cursor: pointer;
  }

  .feedback-banner {
    margin: 0;
    padding: var(--space-2);
    border-radius: var(--radius-sm);
    font-size: var(--font-size-sm);
  }

  .feedback-success {
    background: var(--status-success-bg);
    color: var(--status-success-text);
  }

  .feedback-error {
    background: var(--status-error-bg);
    color: var(--status-error-text);
  }

  .form-actions {
    display: flex;
    align-items: center;
    justify-content: flex-end;
    gap: var(--space-2);
    padding-top: var(--space-2);
    border-top: var(--space-hairline) solid var(--border-subtle);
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

  .btn-danger {
    background: var(--status-error-bg);
    border-color: var(--status-error-text);
    color: var(--status-error-text);
  }
</style>
