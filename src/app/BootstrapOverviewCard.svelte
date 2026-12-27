<script lang="ts">
  // 空仓态引导与本地 Git 环境就绪卡片（严格保留 .bootstrap-card 结构及禁止选区/右键菜单约束，隐藏内部阈值与调试信息）。
  import type { AppBootstrapResponse, CommandError } from '$lib/ipc';
  import { redactActivityText } from '../components/toolbar/Activity.redact';

  let {
    bootstrap,
    lastError,
    isNonTauriFallback,
  }: {
    bootstrap: AppBootstrapResponse | null;
    lastError: CommandError | null;
    isNonTauriFallback: boolean;
  } = $props();

  // 对空仓引导错误文案执行前端凭据脱敏兜底
  const safeErrorMessage = $derived<string>(
    lastError ? redactActivityText(lastError.message) : '',
  );
</script>

<div class="bootstrap-card" data-testid="empty-repo-guide-card">
  <h2 class="panel-heading">开始使用 Turret</h2>
  <p class="guide-lead">
    点击「打开本地仓库」、将仓库文件夹直接拖入窗口，或点击左上角仓库栏（Cmd+Shift+O / Ctrl+O）快速打开、初始化与克隆本地 Git 仓库。
  </p>

  {#if bootstrap}
    <dl class="meta-grid">
      <dt>Git 环境</dt>
      <dd>
        {#if bootstrap.gitAvailable}
          <span class="env-status env-status-ready">已就绪</span>
          {#if bootstrap.gitVersion}
            <span class="env-version">{bootstrap.gitVersion}</span>
          {/if}
        {:else}
          <span class="env-status env-status-error">不可用</span>
          <span>请先安装 Git 并确保可执行文件位于系统 PATH 中</span>
        {/if}
      </dd>
      <dt>客户端版本</dt>
      <dd class="env-version">
        {bootstrap.appName} v{bootstrap.appVersion}
      </dd>
    </dl>
  {:else if lastError}
    <p
      class="error-banner"
      role="alert"
      data-testid="bootstrap-error-banner"
      title={safeErrorMessage}
    >
      环境初始化失败：{safeErrorMessage}
    </p>
  {:else}
    <p class="muted-text">
      {isNonTauriFallback
        ? '当前为界面预览模式，完整仓库读写需在桌面端窗口中使用。'
        : '正在检测本地 Git 运行环境…'}
    </p>
  {/if}
</div>

<style>
  .panel-heading {
    margin: 0 0 var(--space-1) 0;
    font-family: var(--font-sans);
    font-size: var(--font-size-md);
    font-weight: 600;
    color: var(--text-primary);
  }

  .guide-lead {
    margin: 0 0 var(--space-3) 0;
    font-family: var(--font-sans);
    font-size: var(--font-size-sm);
    color: var(--text-secondary);
  }

  .bootstrap-card {
    padding: var(--space-3);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-md);
    background: var(--bg-surface);
    font-family: var(--font-sans);
    font-size: var(--font-size-sm);
    flex-shrink: 0;
  }

  .meta-grid {
    display: grid;
    grid-template-columns: var(--meta-label-width) 1fr;
    gap: var(--space-1-5) var(--space-3);
    margin: 0;
    align-items: center;
  }

  .meta-grid dt {
    color: var(--text-muted);
    font-weight: 500;
  }

  .meta-grid dd {
    margin: 0;
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: var(--space-1-5);
    word-break: break-word;
  }

  .env-status {
    display: inline-flex;
    align-items: center;
    padding: 0 var(--space-1-5);
    border-radius: var(--radius-sm);
    font-size: var(--font-size-xs);
    font-weight: 600;
  }

  .env-status-ready {
    background: var(--status-success-bg);
    color: var(--status-success-text);
  }

  .env-status-error {
    background: var(--status-error-bg);
    color: var(--status-error-text);
  }

  .env-version {
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    color: var(--text-secondary);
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
