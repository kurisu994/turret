<script module lang="ts">
  // Clone 实时进度、阶段中文映射、不确定进度与临时目录清理结果纯逻辑辅助（供 CloneProgress.svelte 与单元测试共用）
  import type { CloneCleanupStatus, ClonePhase } from '$lib/ipc_m11';

  /**
   * 统一隐藏 URL 完整 userinfo（含 user:pass@、FAKE_TOKEN:x@、token@）、
   * 清理敏感查询参数（如 access_token / token / password / api_key / auth / secret 等）
   * 并脱敏 Bearer / Basic 认证令牌。
   */
  export function redactCloneText(input: string): string {
    return input
      .replace(/([a-zA-Z][a-zA-Z0-9+.-]*:\/\/)[^/\s@]+@/g, '$1***@')
      .replace(
        /([?&](?:access_token|private_token|oauth_token|refresh_token|id_token|x-access-token|api_key|apikey|auth|authorization|token|password|passwd|pwd|secret|signature|sig|key|jwt|session|credential)=)[^&#\s]+/gi,
        '$1***',
      )
      .replace(/\b((?:Bearer|Basic)\s+)[A-Za-z0-9._~+/=-]{6,}/gi, '$1***');
  }

  /** Clone 进度组件所处运行生命周期状态 */
  export type CloneProgressStatus =
    | 'running'
    | 'cancelling'
    | 'completed'
    | 'failed'
    | 'cancelled';

  /** 全部 10 个 ClonePhase 到中文阶段名称的冻结映射表 */
  export const CLONE_PHASE_LABELS: Readonly<Record<ClonePhase, string>> =
    Object.freeze({
      Preparing: '准备中',
      Enumerating: '枚举对象',
      Counting: '统计对象',
      Compressing: '压缩对象',
      Receiving: '接收对象',
      Resolving: '解析增量',
      CheckingOut: '检出文件',
      Verifying: '校验仓库',
      Delivering: '交付仓库',
      CleaningUp: '正在清理',
    });

  /** 终态临时目录清理结果的可视化描述 */
  export interface CloneCleanupDescription {
    label: string;
    detail: string;
    tone: 'neutral' | 'success' | 'warning' | 'error';
    requiresManualCheck: boolean;
  }

  /** CloneProgress.svelte 对外公开的 Svelte 5 $props() 接口 */
  export interface CloneProgressProps {
    /** 当前克隆生命周期状态 */
    status: CloneProgressStatus;
    /** 当前所处 Clone 阶段 */
    phase: ClonePhase;
    /** 百分比整数（0..=100）；为 null 表示未知总量，严禁伪造百分比 */
    percent: number | null;
    /** 已接收对象或条目计数 */
    received: number | null;
    /** 总对象或条目计数（未知总量时为 null） */
    total: number | null;
    /** 当前阶段的已脱敏附加说明 */
    message?: string | null;
    /** 目标本地工作区路径（长路径截断展示并带 title 悬停完整路径） */
    targetPath: string;
    /** 已脱敏的远程地址摘要 */
    remoteUrl?: string | null;
    /** 是否处于取消等待清理终态 */
    cancelling?: boolean;
    /** 取消中的补充提示文案 */
    cancelHint?: string | null;
    /** 终态临时目录清理状态 */
    cleanupStatus: CloneCleanupStatus | null;
    /** RetainedUncertain 或 CleanupFailed 时保留的临时目录路径 */
    retainedTempPath: string | null;
    /** 取消按钮回调 */
    onCancel?: () => void;
    /** 是否额外禁用取消按钮 */
    cancelDisabled?: boolean;
  }

  /** 将 ClonePhase 映射为清晰的中文阶段名称 */
  export function getClonePhaseLabel(phase: ClonePhase): string {
    return CLONE_PHASE_LABELS[phase];
  }

  /** 规范化百分比整数（仅有限数值钳位至 0..=100；null 保持 null 绝不伪造百分比） */
  export function normalizeClonePercent(percent: number | null): number | null {
    if (percent === null || typeof percent !== 'number' || !Number.isFinite(percent)) {
      return null;
    }
    return Math.min(100, Math.max(0, Math.round(percent)));
  }

  /** 格式化进度百分比文本：percent 为 null 时严格展示「未知进度」 */
  export function formatClonePercent(percent: number | null): string {
    const normalized = normalizeClonePercent(percent);
    if (normalized === null) {
      return '未知进度';
    }
    return `${normalized}%`;
  }

  /** 格式化 received / total 对象计数文案 */
  export function formatCloneCounts(
    received: number | null,
    total: number | null,
    isTerminal = false,
  ): string {
    const hasReceived =
      received !== null && typeof received === 'number' && Number.isFinite(received);
    const hasTotal =
      total !== null && typeof total === 'number' && Number.isFinite(total) && total > 0;

    if (hasReceived && hasTotal) {
      return `${Math.max(0, Math.trunc(received))} / ${Math.trunc(total)}`;
    }
    if (hasReceived) {
      return `已接收 ${Math.max(0, Math.trunc(received))}`;
    }
    if (hasTotal) {
      return `总计 ${Math.trunc(total)}`;
    }
    return isTerminal ? '—' : '等待传输计数…';
  }

  /** 将 CloneCleanupStatus 映射为中文说明、视觉语义与是否需人工核查 */
  export function getCloneCleanupDescription(
    status: CloneCleanupStatus,
  ): CloneCleanupDescription {
    switch (status) {
      case 'NotNeeded':
        return {
          label: '无需清理临时目录',
          detail: '本次操作未产生需要额外清理的半成品临时目录。',
          tone: 'neutral',
          requiresManualCheck: false,
        };
      case 'Cleaned':
        return {
          label: '临时目录已清理完成',
          detail: '本次克隆产生的临时目录已安全移除，工作区与目标路径无半成品残留。',
          tone: 'success',
          requiresManualCheck: false,
        };
      case 'RetainedUncertain':
        return {
          label: '临时目录已安全保留（归属存疑）',
          detail:
            '无法确认临时目录归属或检测到外部文件改动，为防止误删已保留该目录，请手动核查以下路径后处理。',
          tone: 'warning',
          requiresManualCheck: true,
        };
      case 'CleanupFailed':
        return {
          label: '临时目录清理失败（已保留）',
          detail:
            '自动删除临时目录失败，目录仍保留在磁盘上，请手动检查文件占用或权限并清理以下路径。',
          tone: 'error',
          requiresManualCheck: true,
        };
    }
  }
</script>

<script lang="ts">
  // Clone 进度展示面板：呈现 10 个阶段中文名、精确百分比或未知进度不确定态、取消中等待清理与终态保留路径警示

  let {
    status,
    phase,
    percent,
    received,
    total,
    message = null,
    targetPath,
    remoteUrl = null,
    cancelling = false,
    cancelHint = null,
    cleanupStatus,
    retainedTempPath,
    onCancel = undefined,
    cancelDisabled = false,
  }: CloneProgressProps = $props();

  const phaseLabel = $derived<string>(getClonePhaseLabel(phase));
  const normalizedPercent = $derived<number | null>(normalizeClonePercent(percent));
  const percentLabel = $derived<string>(formatClonePercent(normalizedPercent));
  const isIndeterminate = $derived<boolean>(normalizedPercent === null);
  const isTerminal = $derived<boolean>(
    status === 'completed' || status === 'failed' || status === 'cancelled',
  );
  const isCancellingState = $derived<boolean>(
    !isTerminal && (status === 'cancelling' || cancelling),
  );
  const countsLabel = $derived<string>(
    formatCloneCounts(received, total, isTerminal),
  );

  const statusBadge = $derived.by<{
    text: string;
    tone: 'active' | 'warning' | 'success' | 'error' | 'muted';
  }>(() => {
    if (status === 'completed') {
      return { text: '已完成', tone: 'success' };
    }
    if (status === 'failed') {
      return { text: '克隆失败', tone: 'error' };
    }
    if (status === 'cancelled') {
      return { text: '已取消', tone: 'muted' };
    }
    if (isCancellingState) {
      return { text: '正在取消', tone: 'warning' };
    }
    return { text: '克隆中', tone: 'active' };
  });

  const cleanupDescription = $derived<CloneCleanupDescription | null>(
    cleanupStatus !== null ? getCloneCleanupDescription(cleanupStatus) : null,
  );

  const shouldShowRetainedPath = $derived<boolean>(
    cleanupStatus === 'RetainedUncertain' || cleanupStatus === 'CleanupFailed',
  );

  const trimmedRetainedPath = $derived<string | null>(
    retainedTempPath !== null && retainedTempPath.trim().length > 0
      ? retainedTempPath.trim()
      : null,
  );

  const effectiveCancelHint = $derived<string>(
    cancelHint !== null && cancelHint.trim().length > 0
      ? cancelHint
      : '正在取消，等待进程退出与临时目录清理…',
  );

  const trimmedMessage = $derived<string | null>(
    message !== null && message.trim().length > 0
      ? redactCloneText(message.trim())
      : null,
  );

  const safeRemoteUrl = $derived<string | null>(
    remoteUrl !== null && remoteUrl.trim().length > 0
      ? redactCloneText(remoteUrl.trim())
      : null,
  );
</script>

<section
  class="clone-progress-root"
  data-testid="clone-progress"
  data-status={status}
  data-phase={phase}
  data-indeterminate={isIndeterminate ? 'true' : 'false'}
  aria-label="克隆进度"
  aria-busy={!isTerminal}
>
  <div class="clone-progress-summary">
    <div class="clone-progress-heading">
      <span
        class="clone-progress-phase"
        data-testid="clone-progress-phase"
      >{phaseLabel}</span>
      <span
        class={[
          'clone-status-badge',
          statusBadge.tone === 'active' && 'clone-status-badge-active',
          statusBadge.tone === 'warning' && 'clone-status-badge-warning',
          statusBadge.tone === 'success' && 'clone-status-badge-success',
          statusBadge.tone === 'error' && 'clone-status-badge-error',
          statusBadge.tone === 'muted' && 'clone-status-badge-muted',
        ]}
      >
        {statusBadge.text}
      </span>
    </div>

    <div class="clone-progress-metrics">
      <span
        class="clone-progress-percent"
        data-testid="clone-progress-percent"
      >{percentLabel}</span>
      <span
        class="clone-progress-counts"
        data-testid="clone-progress-counts"
      >{countsLabel}</span>
    </div>
  </div>

  <!-- 确定态平滑填充进度条；percent === null 时切换为独立不确定态样式，绝不伪造百分比 -->
  <div
    class={[
      'clone-progress-track',
      isIndeterminate && 'clone-progress-track-indeterminate',
    ]}
    role="progressbar"
    aria-label="仓库克隆进度"
    aria-valuemin={0}
    aria-valuemax={100}
    aria-valuenow={normalizedPercent ?? undefined}
    aria-valuetext={percentLabel}
  >
    {#if normalizedPercent !== null}
      <div
        class={[
          'clone-progress-fill',
          status === 'completed' && 'clone-progress-fill-success',
          status === 'failed' && 'clone-progress-fill-error',
          status === 'cancelled' && 'clone-progress-fill-muted',
        ]}
        style={`width: ${normalizedPercent}%`}
      ></div>
    {:else}
      <div
        class={[
          'clone-progress-indeterminate-bar',
          isTerminal && 'clone-progress-indeterminate-paused',
        ]}
      ></div>
    {/if}
  </div>

  {#if trimmedMessage !== null}
    <p class="clone-progress-message" title={trimmedMessage}>
      {trimmedMessage}
    </p>
  {/if}

  <dl class="clone-progress-paths">
    {#if safeRemoteUrl !== null}
      <div class="clone-path-row">
        <dt class="clone-path-label">远程地址</dt>
        <dd class="clone-path-value" title={safeRemoteUrl}>
          {safeRemoteUrl}
        </dd>
      </div>
    {/if}
    <div class="clone-path-row">
      <dt class="clone-path-label">目标目录</dt>
      <dd class="clone-path-value" title={targetPath}>
        {targetPath}
      </dd>
    </div>
  </dl>

  {#if isCancellingState}
    <div
      class="clone-cancelling-notice"
      role="status"
      aria-live="polite"
    >
      {effectiveCancelHint}
    </div>
  {/if}

  {#if isTerminal && cleanupDescription !== null}
    <div
      class={[
        'clone-cleanup-card',
        cleanupDescription.tone === 'neutral' && 'clone-cleanup-card-neutral',
        cleanupDescription.tone === 'success' && 'clone-cleanup-card-success',
        cleanupDescription.tone === 'warning' && 'clone-cleanup-card-warning',
        cleanupDescription.tone === 'error' && 'clone-cleanup-card-error',
      ]}
      data-testid="clone-cleanup-status"
      data-cleanup-status={cleanupStatus}
      role={cleanupDescription.requiresManualCheck ? 'alert' : 'status'}
    >
      <div class="clone-cleanup-title">{cleanupDescription.label}</div>
      <p class="clone-cleanup-detail">{cleanupDescription.detail}</p>

      {#if shouldShowRetainedPath && trimmedRetainedPath !== null}
        <div class="clone-retained-block">
          <span class="clone-retained-label">保留临时路径：</span>
          <code
            class="clone-retained-path"
            data-testid="clone-retained-path"
            title={trimmedRetainedPath}
          >{trimmedRetainedPath}</code>
        </div>
      {/if}
    </div>
  {/if}

  {#if !isTerminal}
    <div class="clone-progress-actions">
      <button
        type="button"
        class="clone-cancel-btn"
        data-testid="clone-cancel-btn"
        disabled={cancelDisabled || isCancellingState}
        onclick={() => onCancel?.()}
      >
        {isCancellingState ? '取消中…' : '取消克隆'}
      </button>
    </div>
  {/if}
</section>

<style>
  .clone-progress-root {
    display: flex;
    flex-direction: column;
    gap: var(--space-3);
    padding: var(--space-3);
    background: var(--bg-surface);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-md);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-sm);
    line-height: var(--line-height-base);
  }

  .clone-progress-summary {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    flex-wrap: wrap;
  }

  .clone-progress-heading {
    display: inline-flex;
    align-items: center;
    gap: var(--space-2);
    min-width: 0;
  }

  .clone-progress-phase {
    font-size: var(--font-size-md);
    font-weight: 600;
    color: var(--text-primary);
  }

  .clone-status-badge {
    display: inline-flex;
    align-items: center;
    padding: var(--space-hairline) var(--space-2);
    border-radius: var(--radius-pill);
    font-size: var(--font-size-xs);
    font-weight: 500;
    white-space: nowrap;
  }

  .clone-status-badge-active {
    background: var(--bg-selected);
    color: var(--accent-primary);
  }

  .clone-status-badge-warning {
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
  }

  .clone-status-badge-success {
    background: var(--status-success-bg);
    color: var(--status-success-text);
  }

  .clone-status-badge-error {
    background: var(--status-error-bg);
    color: var(--status-error-text);
  }

  .clone-status-badge-muted {
    background: var(--bg-panel);
    border: var(--space-hairline) solid var(--border-subtle);
    color: var(--text-secondary);
  }

  .clone-progress-metrics {
    display: inline-flex;
    align-items: baseline;
    gap: var(--space-2);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
  }

  .clone-progress-percent {
    font-weight: 600;
    color: var(--text-primary);
  }

  .clone-progress-counts {
    color: var(--text-muted);
  }

  .clone-progress-track {
    position: relative;
    width: 100%;
    height: var(--space-2);
    border-radius: var(--radius-pill);
    background: var(--bg-panel);
    border: var(--space-hairline) solid var(--border-subtle);
    overflow: hidden;
  }

  .clone-progress-track-indeterminate {
    background: var(--bg-surface-hover);
  }

  .clone-progress-fill {
    height: 100%;
    border-radius: var(--radius-pill);
    background: var(--accent-primary);
    transition: width 160ms ease-out;
  }

  .clone-progress-fill-success {
    background: var(--status-success-text);
  }

  .clone-progress-fill-error {
    background: var(--status-error-text);
  }

  .clone-progress-fill-muted {
    background: var(--text-muted);
  }

  .clone-progress-indeterminate-bar {
    position: absolute;
    inset-block: 0;
    left: 0;
    width: 36%;
    border-radius: var(--radius-pill);
    background: var(--accent-primary);
    opacity: 0.78;
    animation: clone-indeterminate-slide 1.4s ease-in-out infinite;
  }

  .clone-progress-indeterminate-paused {
    animation: none;
    opacity: 0.35;
    width: 100%;
    background: var(--text-muted);
  }

  @keyframes clone-indeterminate-slide {
    0% {
      transform: translateX(-100%);
    }
    50% {
      transform: translateX(140%);
    }
    100% {
      transform: translateX(280%);
    }
  }

  @media (prefers-reduced-motion: reduce) {
    .clone-progress-fill {
      transition: none;
    }

    .clone-progress-indeterminate-bar {
      animation: none;
      width: 100%;
      opacity: 0.45;
    }
  }

  .clone-progress-message {
    margin: 0;
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    color: var(--text-secondary);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .clone-progress-paths {
    margin: 0;
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
    padding: var(--space-2);
    border-radius: var(--radius-sm);
    background: var(--bg-panel);
    border: var(--space-hairline) solid var(--border-subtle);
  }

  .clone-path-row {
    display: flex;
    align-items: baseline;
    gap: var(--space-2);
    min-width: 0;
  }

  .clone-path-label {
    flex-shrink: 0;
    font-size: var(--font-size-xs);
    color: var(--text-muted);
    min-width: 3.75rem;
  }

  .clone-path-value {
    margin: 0;
    flex: 1;
    min-width: 0;
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    color: var(--text-secondary);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .clone-cancelling-notice {
    padding: var(--space-2);
    border-radius: var(--radius-sm);
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
    font-size: var(--font-size-xs);
    font-weight: 500;
  }

  .clone-cleanup-card {
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
    padding: var(--space-2) var(--space-3);
    border-radius: var(--radius-sm);
    border: var(--space-hairline) solid var(--border-subtle);
    font-size: var(--font-size-xs);
  }

  .clone-cleanup-card-neutral {
    background: var(--bg-panel);
    color: var(--text-secondary);
  }

  .clone-cleanup-card-success {
    background: var(--status-success-bg);
    color: var(--status-success-text);
    border-color: var(--status-success-text);
  }

  .clone-cleanup-card-warning {
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
    border-color: var(--status-warning-text);
  }

  .clone-cleanup-card-error {
    background: var(--status-error-bg);
    color: var(--status-error-text);
    border-color: var(--status-error-text);
  }

  .clone-cleanup-title {
    font-weight: 600;
  }

  .clone-cleanup-detail {
    margin: 0;
  }

  .clone-retained-block {
    display: flex;
    flex-direction: column;
    gap: var(--space-half);
    margin-top: var(--space-1);
    padding-top: var(--space-1);
    border-top: var(--space-hairline) solid currentColor;
  }

  .clone-retained-label {
    font-weight: 600;
  }

  .clone-retained-path {
    display: block;
    max-width: 100%;
    padding: var(--space-1) var(--space-2);
    border-radius: var(--radius-sm);
    background: var(--bg-panel);
    color: var(--text-primary);
    border: var(--space-hairline) solid var(--border-subtle);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    user-select: text;
    -webkit-user-select: text;
  }

  .clone-progress-actions {
    display: flex;
    justify-content: flex-end;
    gap: var(--space-2);
  }

  .clone-cancel-btn {
    padding: var(--space-1) var(--space-3);
    border: var(--space-hairline) solid var(--status-error-text);
    border-radius: var(--radius-sm);
    background: var(--bg-panel);
    color: var(--status-error-text);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    font-weight: 500;
    cursor: pointer;
    white-space: nowrap;
  }

  .clone-cancel-btn:hover:not(:disabled) {
    background: var(--status-error-bg);
  }

  .clone-cancel-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .clone-cancel-btn:disabled {
    opacity: 0.5;
    cursor: not-allowed;
  }
</style>
