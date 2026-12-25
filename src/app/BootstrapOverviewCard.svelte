<script lang="ts">
  // 空仓态 Bootstrap 与 Diff 阈值概览卡片（严格保留禁止 selectable-text / data-allow-contextmenu 约束与完整 scoped CSS）。
  import type { AppBootstrapResponse, CommandError } from '$lib/ipc';

  let {
    bootstrap,
    lastError,
    isNonTauriFallback,
  }: {
    bootstrap: AppBootstrapResponse | null;
    lastError: CommandError | null;
    isNonTauriFallback: boolean;
  } = $props();
</script>

<div class="bootstrap-card">
  <h2 class="panel-heading">Bootstrap &amp; Diff Inspector</h2>
  {#if bootstrap}
    <dl class="meta-grid">
      <dt>App</dt>
      <dd>
        {bootstrap.appName} v{bootstrap.appVersion}
      </dd>
      <dt>Platform</dt>
      <dd>
        {bootstrap.platform} ({bootstrap.arch})
      </dd>
      <dt>Git</dt>
      <dd>
        {bootstrap.gitAvailable
          ? bootstrap.gitVersion ?? 'Available'
          : 'Unavailable'}
      </dd>
      <dt>Diff Limits</dt>
      <dd>
        {bootstrap.diffThresholds.maxDiffLines} lines /
        {bootstrap.diffThresholds.maxDiffBytes} bytes /
        {bootstrap.diffThresholds.maxDiffLineChars} chars
      </dd>
    </dl>
  {:else if lastError}
    <p class="error-banner">
      [{lastError.code}] {lastError.message}
    </p>
  {:else}
    <p class="muted-text">
      {isNonTauriFallback
        ? 'Running outside Tauri desktop shell. IPC runtime checks are in preview mode.'
        : 'Waiting for Tauri app_bootstrap response...'}
    </p>
  {/if}
</div>

<style>
  .panel-heading {
    margin: 0 0 var(--space-2) 0;
    font-size: var(--font-size-sm);
    font-weight: 600;
    color: var(--text-secondary);
  }

  .bootstrap-card {
    padding: var(--space-3);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-md);
    background: var(--bg-surface);
    font-size: var(--font-size-sm);
    flex-shrink: 0;
  }

  .meta-grid {
    display: grid;
    grid-template-columns: var(--meta-label-width) 1fr;
    gap: var(--space-1) var(--space-3);
    margin: 0;
  }

  .meta-grid dt {
    color: var(--text-muted);
    font-weight: 500;
  }

  .meta-grid dd {
    margin: 0;
    font-family: var(--font-mono);
    word-break: break-word;
  }

  .error-banner {
    margin: 0;
    padding: var(--space-2);
    border-radius: var(--radius-sm);
    background: var(--status-error-bg);
    color: var(--status-error-text);
  }

  .muted-text {
    margin: 0;
    color: var(--text-muted);
    font-size: var(--font-size-sm);
  }
</style>
