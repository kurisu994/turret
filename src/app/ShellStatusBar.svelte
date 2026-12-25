<script lang="ts">
  // 底部状态栏内容与明暗主题切换器：无外层容器，直接作为外层 footer.turret-statusbar 的左右 Flex 子项渲染。
  import { actionsStore } from '$stores/actions.svelte';
  import { repoStore } from '$stores/repo.svelte';
  import type { ThemeMode } from './shell-constants';
  import type { ShellDerivedState } from './shell-derived.svelte';
  import type { ShellViewState } from './shell-view-state.svelte';

  let {
    ui,
    shellDerived,
    onSelectThemeMode,
  }: {
    ui: ShellViewState;
    shellDerived: ShellDerivedState;
    onSelectThemeMode: (mode: ThemeMode) => void;
  } = $props();

  const THEME_MODES: readonly ThemeMode[] = ['auto', 'light', 'dark'];
</script>

<div class="statusbar-left">
  <span>{shellDerived.bootstrapHealthText}</span>
  <span class="statusbar-divider">|</span>
  <span>focusScope: {actionsStore.activeFocusScope}</span>
  <span class="statusbar-divider">|</span>
  <span>textInput: {actionsStore.isTextInputFocused ? 'true' : 'false'}</span>
  <span class="statusbar-divider">|</span>
  <span>stateVersion: {repoStore.stateVersion}</span>
</div>

<div class="theme-switcher" role="group" aria-label="界面主题切换">
  {#each THEME_MODES as mode (mode)}
    <button
      type="button"
      class={['theme-btn', ui.themeMode === mode && 'theme-btn-active']}
      aria-pressed={ui.themeMode === mode}
      onclick={() => onSelectThemeMode(mode)}
    >
      {mode}
    </button>
  {/each}
</div>

<style>
  .statusbar-left {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    overflow: hidden;
    white-space: nowrap;
  }

  .statusbar-divider {
    color: var(--border-strong);
  }

  .theme-switcher {
    display: flex;
    align-items: center;
    gap: var(--space-1);
  }

  .theme-btn {
    padding: var(--space-hairline) var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    color: var(--text-secondary);
    font-size: var(--font-size-xs);
    cursor: pointer;
    text-transform: capitalize;
  }

  .theme-btn-active {
    background: var(--accent-primary);
    color: var(--accent-contrast);
    border-color: var(--accent-primary);
  }
</style>
