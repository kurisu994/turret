<script lang="ts">
  // 应用设置抽屉视图（AI Settings / General Settings / 仓库身份）：仅负责展示与事件转发，保存阻断由主壳状态驱动。
  import type { RepoIdentityUpdateResponse } from '$lib/ipc_m11';
  import type { AiSettingsState, SettingsStore } from '$stores/settings.svelte';
  import AiSettings from '../components/settings/AiSettings.svelte';
  import GeneralSettings from '../components/settings/GeneralSettings.svelte';
  import RepoIdentity from '../components/settings/RepoIdentity.svelte';
  import type { AppAiConfigState } from './ai-config';

  let {
    settingsTab,
    repoIdentitySaving,
    aiRecoveryBlocked,
    aiConfigState,
    settingsStore,
    repoId,
    activeRepoLabel,
    inert = false,
    onSelectTab,
    onRequestClose,
    onNotice,
    onAiSaved,
    onAiReset,
    onApiKeyChange,
    onIdentitySaved,
    onIdentityRecover,
    onIdentitySavingChange,
  }: {
    settingsTab: 'ai' | 'general' | 'identity';
    repoIdentitySaving: boolean;
    aiRecoveryBlocked: boolean;
    aiConfigState: AppAiConfigState;
    settingsStore: SettingsStore;
    repoId: string | null;
    activeRepoLabel: string | null;
    /** 任意模态对话框打开期间对背景设置抽屉施加交互隔离（W3B-R2-P1-01） */
    inert?: boolean;
    onSelectTab: (tab: 'ai' | 'general' | 'identity') => void;
    onRequestClose: () => void;
    onNotice: (notice: string | null) => void;
    onAiSaved: (savedAi: AiSettingsState) => void;
    onAiReset: (resetAi: AiSettingsState) => void;
    onApiKeyChange: () => void;
    onIdentitySaved: (response: RepoIdentityUpdateResponse) => void;
    onIdentityRecover: (repoId: string) => Promise<void>;
    onIdentitySavingChange: (saving: boolean) => void;
  } = $props();
</script>

<section
  class="settings-drawer"
  data-testid="settings-drawer"
  aria-label="应用与 AI 设置面板"
  inert={inert ? true : undefined}
  aria-hidden={inert ? 'true' : undefined}
>
  <div class="settings-drawer-header">
    <div class="settings-tabs" role="tablist" aria-label="设置分类">
      <button
        type="button"
        role="tab"
        class={['settings-tab-btn', settingsTab === 'ai' && 'settings-tab-btn-active']}
        aria-selected={settingsTab === 'ai'}
        disabled={repoIdentitySaving}
        onclick={() => {
          if (repoIdentitySaving) {
            onNotice('正在保存单仓身份配置，请等待保存完成后再切换设置页签。');
            return;
          }
          onSelectTab('ai');
        }}
      >
        AI Settings
      </button>
      <button
        type="button"
        role="tab"
        class={[
          'settings-tab-btn',
          settingsTab === 'general' && 'settings-tab-btn-active',
        ]}
        aria-selected={settingsTab === 'general'}
        disabled={repoIdentitySaving}
        onclick={() => {
          if (repoIdentitySaving) {
            onNotice('正在保存单仓身份配置，请等待保存完成后再切换设置页签。');
            return;
          }
          onSelectTab('general');
        }}
      >
        General Settings
      </button>
      <button
        type="button"
        role="tab"
        class={[
          'settings-tab-btn',
          settingsTab === 'identity' && 'settings-tab-btn-active',
        ]}
        data-testid="settings-tab-identity"
        aria-selected={settingsTab === 'identity'}
        onclick={() => {
          onSelectTab('identity');
        }}
      >
        仓库身份
      </button>
    </div>
    <button
      type="button"
      class="notice-close-btn"
      data-testid="settings-close-btn"
      disabled={repoIdentitySaving}
      onclick={() => {
        if (repoIdentitySaving) {
          onNotice('正在保存单仓身份配置，请等待保存完成后再关闭设置面板。');
          return;
        }
        onRequestClose();
      }}
    >
      {repoIdentitySaving ? '保存中…' : '关闭设置'}
    </button>
  </div>
  <div class="settings-drawer-body">
    {#if settingsTab === 'ai'}
      {#if settingsStore.endpointBindingRequired && !settingsStore.endpointConfirmationRequired && (settingsStore.recoveryBlockCode === null || settingsStore.recoveryBlockCode === 'unbound_endpoint_credential')}
        <div
          class="error-banner"
          role="alert"
          data-testid="settings-endpoint-binding-required-banner"
        >
          已保存的 API Key 尚未绑定 AI 端点，已阻断自动同步与 AI 生成（绝不静默回落默认端点），请核对 Base URL 并重新保存 API Key 以建立端点绑定。
        </div>
      {:else if aiRecoveryBlocked}
        <div
          class="error-banner"
          role="alert"
          data-testid="settings-endpoint-confirmation-banner"
        >
          {settingsStore.recoveryBlockReason ??
            aiConfigState.recoveryBlockReason ??
            '本地 AI 设置未能安全恢复，已阻止自动同步默认端点，请核对 Base URL 并点击「保存 AI 配置」重新确认。'}
        </div>
      {:else if settingsStore.endpointBindingMismatch}
        <div
          class="error-banner"
          role="alert"
          data-testid="settings-endpoint-binding-mismatch-banner"
        >
          当前 AI Base URL 与已保存凭据绑定的端点不一致，请重新保存对应端点的 API Key 后再生成。
        </div>
      {/if}
      <AiSettings
        store={settingsStore}
        autoLoad={false}
        onSaved={onAiSaved}
        onReset={onAiReset}
        onApiKeyChange={onApiKeyChange}
      />
    {:else if settingsTab === 'general'}
      <GeneralSettings store={settingsStore} autoLoad={false} />
    {:else}
      <RepoIdentity
        {repoId}
        repoLabel={activeRepoLabel}
        onClose={() => {
          if (!repoIdentitySaving) {
            onRequestClose();
          }
        }}
        onSaved={onIdentitySaved}
        recoverRepo={onIdentityRecover}
        onSavingChange={onIdentitySavingChange}
      />
    {/if}
  </div>
</section>

<style>
  .settings-drawer {
    display: flex;
    flex-direction: column;
    max-height: 75%;
    border-bottom: var(--space-hairline) solid var(--border-strong);
    background: var(--bg-panel);
    overflow: hidden;
    flex-shrink: 0;
  }

  .settings-drawer-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    padding: var(--space-1) var(--space-3);
    background: var(--bg-toolbar);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
    flex-shrink: 0;
  }

  .settings-tabs {
    display: flex;
    align-items: center;
    gap: var(--space-1);
  }

  .settings-tab-btn {
    padding: var(--space-half) var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    color: var(--text-secondary);
    font-size: var(--font-size-xs);
    cursor: pointer;
  }

  .settings-tab-btn-active {
    background: var(--bg-selected);
    border-color: var(--accent-primary);
    color: var(--text-primary);
    font-weight: 600;
  }

  .settings-drawer-body {
    flex: 1 1 auto;
    min-height: 0;
    overflow-y: auto;
    padding: var(--space-2) var(--space-3);
  }

  .notice-close-btn {
    padding: var(--space-half) var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    color: var(--text-primary);
    font-size: var(--font-size-xs);
    cursor: pointer;
  }

  .error-banner {
    margin: 0;
    padding: var(--space-2);
    border-radius: var(--radius-sm);
    background: var(--status-error-bg);
    color: var(--status-error-text);
  }
</style>
