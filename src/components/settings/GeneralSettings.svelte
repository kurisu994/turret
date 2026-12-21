<script module lang="ts">
  // 导出常规设置默认常量、纯校验函数与表单控制器，供父组件与单元测试直接复用
  export {
    DEFAULT_GENERAL_SETTINGS,
    createGeneralSettingsFormController,
    validateExternalToolPath,
    validateGeneralSettings,
    validateGitPath,
    type GeneralSettingsField,
    type GeneralSettingsFormController,
    type GeneralSettingsState,
    type GeneralValidationErrors,
    type SettingsFeedbackState,
  } from '$stores/settings.svelte';
</script>

<script lang="ts">
  // 常规设置面板：配置 Git 可执行路径（支持空值自动探测与带空格路径）、外部编辑器与外部 Diff 工具
  import { untrack } from 'svelte';
  import {
    createGeneralSettingsFormController,
    settingsStore,
    type GeneralSettingsState,
    type SettingsStore,
  } from '$stores/settings.svelte';

  interface GeneralSettingsProps {
    /** 绑定的设置 Store 实例（省略时默认使用全局 settingsStore） */
    store?: SettingsStore;
    /** 客户端挂载后若 Store 尚未加载，是否自动触发一次 load() */
    autoLoad?: boolean;
    /** 表单控件 ID 前缀（避免多实例挂载时 ID 冲突） */
    idPrefix?: string;
    /** 保存成功回调 */
    onSaved?: (settings: GeneralSettingsState) => void;
    /** 重置默认成功回调 */
    onReset?: (settings: GeneralSettingsState) => void;
  }

  let {
    store = settingsStore,
    autoLoad = true,
    idPrefix = 'settings-general',
    onSaved,
    onReset,
  }: GeneralSettingsProps = $props();

  const form = createGeneralSettingsFormController(() => store);

  const gitPathInputId = $derived(`${idPrefix}-git-path`);
  const gitPathHintId = $derived(`${idPrefix}-git-path-hint`);
  const gitPathErrorId = $derived(`${idPrefix}-git-path-error`);
  const externalEditorInputId = $derived(`${idPrefix}-external-editor`);
  const externalEditorHintId = $derived(`${idPrefix}-external-editor-hint`);
  const externalEditorErrorId = $derived(`${idPrefix}-external-editor-error`);
  const externalDiffToolInputId = $derived(`${idPrefix}-external-diff-tool`);
  const externalDiffToolHintId = $derived(`${idPrefix}-external-diff-tool-hint`);
  const externalDiffToolErrorId = $derived(`${idPrefix}-external-diff-tool-error`);

  const hasAnyError = $derived<boolean>(
    Boolean(
      form.errors.gitPath ||
        form.errors.externalEditor ||
        form.errors.externalDiffTool,
    ),
  );

  // Store 切换时清空本地草稿，首次挂载按需加载持久化配置（untrack 避免 isBusy 变化重复触发）
  let lastBoundStore: SettingsStore | null = null;
  $effect(() => {
    const activeStore = store;
    const shouldLoad = autoLoad;
    if (lastBoundStore !== null && lastBoundStore !== activeStore) {
      untrack(() => {
        form.clearDraft();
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

  function handleSubmit(event: SubmitEvent): void {
    event.preventDefault();
    const result = form.submit();
    if (result.ok) {
      onSaved?.({ ...store.general });
    }
  }

  function handleResetDefaults(): void {
    const result = form.resetToDefaults();
    if (result.ok) {
      onReset?.({ ...store.general });
    }
  }
</script>

<section
  class="settings-panel"
  data-testid="general-settings-panel"
  data-dirty={form.isDirty ? 'true' : 'false'}
  data-has-errors={hasAnyError ? 'true' : 'false'}
  aria-label="常规设置"
>
  <header class="panel-header">
    <h2 class="panel-title">常规设置 (General)</h2>
    <p class="panel-subtitle">
      配置本机 Git 可执行路径及外部编辑器、外部 Diff 工具命令；所有配置仅写入应用数据区。
    </p>
  </header>

  <form
    class="settings-form"
    data-testid="general-settings-form"
    novalidate
    onsubmit={handleSubmit}
  >
    <div class="field-group">
      <label class="field-label" for={gitPathInputId}>Git 可执行路径</label>
      <input
        id={gitPathInputId}
        type="text"
        class={['field-input', form.errors.gitPath && 'field-input-error']}
        data-testid="general-git-path-input"
        value={form.gitPath}
        placeholder="留空自动探测系统 Git（支持带空格路径）"
        spellcheck="false"
        autocomplete="off"
        aria-invalid={form.errors.gitPath ? 'true' : undefined}
        aria-describedby={form.errors.gitPath ? gitPathErrorId : gitPathHintId}
        oninput={(event) => form.setField('gitPath', event.currentTarget.value)}
      />
      <p
        id={gitPathHintId}
        class="field-hint"
        data-testid="general-git-path-hint"
      >
        留空时自动探测系统 PATH 中的 Git；支持含空格的自定义路径，例如
        <code>/Applications/Xcode.app/Contents/Developer/usr/bin/git</code> 或
        <code>C:\Program Files\Git\cmd\git.exe</code>。
      </p>
      {#if form.errors.gitPath}
        <p
          id={gitPathErrorId}
          class="field-error"
          role="alert"
          data-testid="general-git-path-error"
        >
          {form.errors.gitPath}
        </p>
      {/if}
    </div>

    <div class="field-group">
      <label class="field-label" for={externalEditorInputId}>外部编辑器</label>
      <input
        id={externalEditorInputId}
        type="text"
        class={['field-input', form.errors.externalEditor && 'field-input-error']}
        data-testid="general-external-editor-input"
        value={form.externalEditor}
        placeholder="例如 code --wait 或 /Applications/Visual Studio Code.app/Contents/Resources/app/bin/code"
        spellcheck="false"
        autocomplete="off"
        aria-invalid={form.errors.externalEditor ? 'true' : undefined}
        aria-describedby={form.errors.externalEditor
          ? externalEditorErrorId
          : externalEditorHintId}
        oninput={(event) => form.setField('externalEditor', event.currentTarget.value)}
      />
      <p
        id={externalEditorHintId}
        class="field-hint"
        data-testid="general-external-editor-hint"
      >
        用于冲突文件或变更文件的「用外部编辑器打开」动作，支持可执行文件完整路径或命令。
      </p>
      {#if form.errors.externalEditor}
        <p
          id={externalEditorErrorId}
          class="field-error"
          role="alert"
          data-testid="general-external-editor-error"
        >
          {form.errors.externalEditor}
        </p>
      {/if}
    </div>

    <div class="field-group">
      <label class="field-label" for={externalDiffToolInputId}>外部 Diff 工具</label>
      <input
        id={externalDiffToolInputId}
        type="text"
        class={['field-input', form.errors.externalDiffTool && 'field-input-error']}
        data-testid="general-external-diff-tool-input"
        value={form.externalDiffTool}
        placeholder="例如 opendiff、bcomp 或 code --diff"
        spellcheck="false"
        autocomplete="off"
        aria-invalid={form.errors.externalDiffTool ? 'true' : undefined}
        aria-describedby={form.errors.externalDiffTool
          ? externalDiffToolErrorId
          : externalDiffToolHintId}
        oninput={(event) => form.setField('externalDiffTool', event.currentTarget.value)}
      />
      <p
        id={externalDiffToolHintId}
        class="field-hint"
        data-testid="general-external-diff-tool-hint"
      >
        留空时遵循系统或 Git 默认配置；支持填写外部对比工具路径或启动命令。
      </p>
      {#if form.errors.externalDiffTool}
        <p
          id={externalDiffToolErrorId}
          class="field-error"
          role="alert"
          data-testid="general-external-diff-tool-error"
        >
          {form.errors.externalDiffTool}
        </p>
      {/if}
    </div>

    {#if store.storageError}
      <p
        class="feedback-banner feedback-error"
        role="alert"
        data-testid="general-storage-error"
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
        data-testid="general-settings-feedback"
        data-feedback-kind={form.feedback.kind}
      >
        {form.feedback.message}
      </p>
    {/if}

    <div class="form-actions">
      <button
        type="button"
        class="btn btn-secondary"
        data-testid="general-reset-button"
        disabled={store.isBusy}
        onclick={handleResetDefaults}
      >
        重置默认
      </button>
      <button
        type="submit"
        class="btn btn-primary"
        data-testid="general-save-button"
        disabled={store.isBusy}
      >
        保存常规设置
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

  .field-input {
    width: 100%;
    box-sizing: border-box;
    padding: var(--space-1) var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-input);
    color: var(--text-primary);
    font-family: var(--font-mono);
    font-size: var(--font-size-sm);
  }

  .field-input:focus {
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
