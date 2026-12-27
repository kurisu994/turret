<script module lang="ts">
  import { listenIpcEvent, type RepoSnapshot, type UnlistenFn } from '$lib/ipc';
  import {
    DEFAULT_MAX_LINES_PER_TASK,
    DEFAULT_MAX_TASKS,
    BACKEND_OPERATION_CANCEL_PREFIX,
    TERMINAL_ACTIVITY_STATUSES,
    invokeCancelBackendOperation,
    isTerminalActivityStatus,
    getActivityStatusLabel,
    formatActivityDuration,
    type ActivityTaskStatus,
    type ActivityConflictTaskDisplayState,
    type ActivityRepoConflictState,
    type ActivityHookOutputPayload,
    type ActivityOutputStream,
    type ActivityOutputLine,
    type ActivityTaskRecord,
    type ActivityTaskSummary,
    type ActivitySummaryContext,
    type StartActivityTaskInput,
    type AppendActivityOutputInput,
    type ActivityCancelContext,
    type ActivityCancelHandler,
    type ActivityControllerState,
    type ActivityControllerOptions,
    type ActivityController,
  } from './Activity.types';
  import {
    isSensitiveKeyName,
    redactActivityText,
    redactUnknownValue,
    redactCommandError,
  } from './Activity.redact';
  import {
    computeActivitySummary,
    createActivityController,
    ACTIVITY_COMMIT_HOOK_EVENT,
  } from './Activity.controller';
  import {
    isRecoverableConflictError,
    resolveActivityTaskConflictDisplayState,
    resolveErrorLogOutputs,
  } from './Activity.taskModel';
  export {
    DEFAULT_MAX_LINES_PER_TASK, DEFAULT_MAX_TASKS, BACKEND_OPERATION_CANCEL_PREFIX,
    TERMINAL_ACTIVITY_STATUSES, invokeCancelBackendOperation, isTerminalActivityStatus,
    getActivityStatusLabel, formatActivityDuration, isSensitiveKeyName,
    redactActivityText, redactUnknownValue, redactCommandError,
    computeActivitySummary, createActivityController, isRecoverableConflictError,
    resolveActivityTaskConflictDisplayState, resolveErrorLogOutputs,
    ACTIVITY_COMMIT_HOOK_EVENT,
    type ActivityTaskStatus, type ActivityConflictTaskDisplayState, type ActivityRepoConflictState,
    type ActivityHookOutputPayload, type ActivityOutputStream,
    type ActivityOutputLine, type ActivityTaskRecord, type ActivityTaskSummary,
    type ActivitySummaryContext, type StartActivityTaskInput, type AppendActivityOutputInput,
    type ActivityCancelContext, type ActivityCancelHandler, type ActivityControllerState, type ActivityControllerOptions,
    type ActivityController,
  };
</script>

<script lang="ts">
  // 实时活动输出与取消面板：非模态停靠抽屉、stdout/stderr/system 分色日志、凭据兜底脱敏、多任务切换与终态自动解绑
  import { onDestroy } from 'svelte';

  interface ActivityProps {
    /** 可注入共享活动控制器实例；缺省时由面板内部维护独立控制器 */
    controller?: ActivityController;
    /** 面板展开状态（非模态展示，关闭时不渲染拦截层） */
    open?: boolean;
    /** 面板 DOM 标识，供工具栏按钮 aria-controls 关联 */
    panelId?: string;
    /** 可选受控当前查看任务 ID */
    selectedTaskId?: string | null;
    /** 可选当前活跃仓库 ID（用于按仓隔离当前待解决冲突徽标与同步任务取消权限） */
    activeRepoId?: string | null;
    /** 可选当前活跃仓库选择代次（用于阻止 A→B→A 回切后取消旧代次同步任务） */
    activeSelectionGeneration?: number | null;
    /** 可选当前活跃仓库最新快照（用于结合仓库状态计算当前待解决冲突计数） */
    activeSnapshot?: RepoSnapshot | null;
    /** 是否自动订阅后端提交 Hook 实时输出事件（默认 true，组件卸载时立即解绑） */
    listenCommitHookEvents?: boolean;
    /** 卸载时是否销毁控制器（外部传入控制器默认 false，内部自建默认 true） */
    disposeOnUnmount?: boolean;
    /** 点击关闭/收起面板回调 */
    onClose?: () => void;
    /** 切换查看历史或并发任务回调 */
    onSelectTask?: (taskId: string) => void;
    /** 点击取消操作按钮回调 */
    onCancelTask?: ActivityCancelHandler;
  }

  let {
    controller,
    open = true,
    panelId = 'turret-activity-panel',
    selectedTaskId = undefined,
    activeRepoId = undefined,
    activeSelectionGeneration = undefined,
    activeSnapshot = undefined,
    listenCommitHookEvents = true,
    disposeOnUnmount,
    onClose,
    onSelectTask,
    onCancelTask,
  }: ActivityProps = $props();

  const fallbackController = createActivityController();
  const activeController = $derived<ActivityController>(controller ?? fallbackController);

  let stateVersionTick = $state<number>(0);

  // 订阅活动控制器状态变更；切换控制器或卸载时立即解绑旧监听
  $effect(() => {
    const target = activeController;
    const unsubscribe = target.subscribe(() => {
      stateVersionTick += 1;
    });

    return () => {
      unsubscribe();
    };
  });

  // 组件真正卸载时按策略销毁控制器，防止动态切换 props 误销毁复用控制器
  onDestroy(() => {
    const shouldDispose = disposeOnUnmount ?? (controller === undefined);
    if (shouldDispose) {
      activeController.dispose();
    }
  });

  // 挂载后端 Hook 实时输出流监听；卸载或禁用时立即释放防止泄漏
  $effect(() => {
    if (!listenCommitHookEvents) {
      return;
    }
    const target = activeController;
    let active = true;
    let unlisten: UnlistenFn | null = null;

    void listenIpcEvent<ActivityHookOutputPayload>(ACTIVITY_COMMIT_HOOK_EVENT, (envelope) => {
      if (!active) {
        return;
      }
      target.ingestHookOutputEvent(envelope);
    })
      .then((fn) => {
        if (!active) {
          fn();
          return;
        }
        unlisten = fn;
      })
      .catch(() => {
        // 非 Tauri 或注册异常时静默兜底，防止未处理 Promise 拒绝
      });

    return () => {
      active = false;
      unlisten?.();
      unlisten = null;
    };
  });

  const controllerState = $derived.by<ActivityControllerState>(() => {
    void stateVersionTick;
    return activeController.getState();
  });

  const summaryContext = $derived.by<ActivitySummaryContext>(() => {
    void stateVersionTick;
    return {
      ...(activeRepoId !== undefined ? { activeRepoId } : {}),
      ...(activeSnapshot !== undefined ? { activeSnapshot } : {}),
      ...(controllerState.repoConflictTracking !== undefined
        ? { repoConflictTracking: controllerState.repoConflictTracking }
        : {}),
    };
  });

  const displaySummary = $derived.by<ActivityTaskSummary>(() => {
    void stateVersionTick;
    if (activeRepoId !== undefined || activeSnapshot !== undefined) {
      return activeController.getSummary(summaryContext);
    }
    return controllerState.summary;
  });

  /** 获取任务在当前仓库上下文下的展示状态文案（严格区分当前未解决冲突、等待 Continue 与历史已恢复冲突） */
  function resolveTaskStatusDisplay(task: ActivityTaskRecord): {
    label: string;
    pillClass: string;
    conflictLifecycle: ActivityConflictTaskDisplayState | null;
  } {
    if (task.status === 'running' && task.cancelling) {
      return {
        label: '正在取消',
        pillClass: 'status-pill-running',
        conflictLifecycle: null,
      };
    }
    if (task.status === 'conflict') {
      const lifecycle = resolveActivityTaskConflictDisplayState(
        task,
        controllerState.tasks,
        summaryContext,
      );
      if (lifecycle === 'active_conflict') {
        return {
          label: '冲突待解决',
          pillClass: 'status-pill-conflict',
          conflictLifecycle: lifecycle,
        };
      }
      if (lifecycle === 'pending_continue') {
        return {
          label: '待继续',
          pillClass: 'status-pill-pending-continue',
          conflictLifecycle: lifecycle,
        };
      }
      return {
        label: '已恢复冲突',
        pillClass: 'status-pill-resolved-conflict',
        conflictLifecycle: lifecycle,
      };
    }
    return {
      label: getActivityStatusLabel(task.status),
      pillClass: `status-pill-${task.status}`,
      conflictLifecycle: null,
    };
  }

  const selectedTaskDisplay = $derived.by(() =>
    effectiveSelectedTask ? resolveTaskStatusDisplay(effectiveSelectedTask) : null,
  );

  const tasksWithDisplay = $derived.by(() =>
    controllerState.tasks.map((task) => ({
      task,
      display: resolveTaskStatusDisplay(task),
    })),
  );

  const effectiveSelectedTask = $derived.by<ActivityTaskRecord | null>(() => {
    const tasks = controllerState.tasks;
    if (tasks.length === 0) {
      return null;
    }
    const preferredId =
      selectedTaskId !== undefined ? selectedTaskId : controllerState.selectedTaskId;
    if (preferredId !== null) {
      const matched = tasks.find((task) => task.taskId === preferredId);
      if (matched) {
        return matched;
      }
    }
    return tasks[0] ?? null;
  });

  const hasFinishedTasks = $derived<boolean>(
    controllerState.tasks.some((task) => isTerminalActivityStatus(task.status)),
  );

  const cancelContext = $derived<ActivityCancelContext | undefined>(
    activeRepoId !== undefined || activeSelectionGeneration !== undefined
      ? {
          ...(activeRepoId !== undefined ? { activeRepoId } : {}),
          ...(activeSelectionGeneration !== undefined
            ? { activeSelectionGeneration }
            : {}),
        }
      : undefined,
  );

  // 仅对显式绑定 selectionGeneration 的任务（如远端同步）校验活跃会话归属，非同步任务保持既有交互语义
  const isSelectedTaskStaleSyncSession = $derived.by<boolean>(() => {
    void stateVersionTick;
    const task = effectiveSelectedTask;
    if (
      task === null ||
      task.selectionGeneration === null ||
      task.selectionGeneration === undefined
    ) {
      return false;
    }
    const effectiveActiveRepoId =
      activeRepoId !== undefined
        ? activeRepoId
        : activeController.getActiveRepoId?.();
    if (
      effectiveActiveRepoId !== undefined &&
      task.repoId !== null &&
      effectiveActiveRepoId !== task.repoId
    ) {
      return true;
    }
    const effectiveActiveGen =
      activeSelectionGeneration !== undefined
        ? activeSelectionGeneration
        : (activeController.getActiveSelectionGeneration?.() ?? undefined);
    if (
      effectiveActiveGen !== undefined &&
      effectiveActiveGen !== null &&
      effectiveActiveGen !== task.selectionGeneration
    ) {
      return true;
    }
    if (activeSelectionGeneration === null) {
      return true;
    }
    return false;
  });

  const canCancelSelected = $derived<boolean>(
    effectiveSelectedTask !== null &&
      !isSelectedTaskStaleSyncSession &&
      activeController.canCancel(
        effectiveSelectedTask.taskId,
        Boolean(onCancelTask),
        cancelContext,
      ),
  );

  const showCancelSelectedButton = $derived<boolean>(
    effectiveSelectedTask !== null &&
      effectiveSelectedTask.status === 'running' &&
      !isSelectedTaskStaleSyncSession &&
      (canCancelSelected || effectiveSelectedTask.cancelling),
  );

  function handleSelectTask(taskId: string): void {
    activeController.selectTask(taskId);
    onSelectTask?.(taskId);
  }

  function handleCancelClick(): void {
    if (!effectiveSelectedTask || !canCancelSelected) {
      return;
    }
    void activeController.requestCancel(
      effectiveSelectedTask.taskId,
      onCancelTask,
      cancelContext,
    );
  }

  function handleClearFinished(): void {
    activeController.clearFinishedTasks();
  }
</script>

{#if open}
  <div
    id={panelId}
    class="activity-drawer"
    role="region"
    aria-label="实时活动输出与取消面板"
    data-testid="activity-panel"
    data-non-modal="true"
    data-modal="false"
    data-running-count={displaySummary.runningCount}
    data-conflict-count={displaySummary.conflictCount}
    data-pending-continue-count={displaySummary.pendingContinueCount ?? 0}
    data-failed-count={displaySummary.failedCount}
    data-active-subscriptions={controllerState.activeSubscriptionCount}
  >
    <header class="activity-header">
      <div class="activity-header-left">
        <strong class="activity-heading">活动输出</strong>
        <span
          class={[
            'activity-badge',
            displaySummary.hasRunning && 'activity-badge-running',
            !displaySummary.hasRunning &&
              displaySummary.hasFailure &&
              'activity-badge-failed',
            !displaySummary.hasRunning &&
              !displaySummary.hasFailure &&
              displaySummary.hasConflict &&
              'activity-badge-conflict',
            !displaySummary.hasRunning &&
              !displaySummary.hasFailure &&
              !displaySummary.hasConflict &&
              displaySummary.hasPendingContinue &&
              'activity-badge-pending-continue',
          ]}
          data-testid="activity-summary-badge"
          aria-live="polite"
        >
          {#if displaySummary.hasRunning}
            运行中 {displaySummary.runningCount}
          {:else if displaySummary.hasFailure}
            失败 {displaySummary.failedCount}
          {:else if displaySummary.hasConflict}
            冲突待解决 {displaySummary.conflictCount}
          {:else if displaySummary.hasPendingContinue}
            等待继续 {displaySummary.pendingContinueCount ?? 1}
          {:else}
            空闲
          {/if}
        </span>
        <span class="activity-non-modal-hint" data-testid="activity-non-modal-hint">
          非阻塞面板 · 进行中可继续浏览与选择工作区文件
        </span>
      </div>

      <div class="activity-header-actions">
        {#if hasFinishedTasks}
          <button
            type="button"
            class="activity-btn"
            data-testid="activity-clear-finished-button"
            onclick={handleClearFinished}
          >
            清理已完成
          </button>
        {/if}

        {#if onClose}
          <button
            type="button"
            class="activity-btn"
            data-testid="activity-close-button"
            aria-label="收起活动输出面板"
            onclick={onClose}
          >
            收起
          </button>
        {/if}
      </div>
    </header>

    <div class="activity-body">
      {#if controllerState.tasks.length === 0}
        <p class="activity-empty" data-testid="activity-empty-state">
          暂无活动记录。打开仓库、刷新或执行提交钩子时将在此实时展示输出。
        </p>
      {:else}
        <!-- 左侧任务列表：支持多任务并发与历史切换查看 -->
        <aside
          class="activity-task-list"
          aria-label="活动任务列表"
          data-testid="activity-task-list"
        >
          {#each tasksWithDisplay as { task, display: taskDisplay } (task.taskId)}
            <button
              type="button"
              class={[
                'activity-task-item',
                effectiveSelectedTask?.taskId === task.taskId && 'activity-task-item-selected',
              ]}
              data-testid={`activity-task-item-${task.taskId}`}
              data-task-id={task.taskId}
              data-task-status={task.status}
              data-conflict-lifecycle={taskDisplay.conflictLifecycle ?? ''}
              data-task-cancelling={task.cancelling ? 'true' : 'false'}
              aria-current={effectiveSelectedTask?.taskId === task.taskId ? 'true' : undefined}
              onclick={() => handleSelectTask(task.taskId)}
            >
              <div class="task-item-top">
                <span class="task-item-title">{task.title}</span>
                <span
                  class={['status-pill', taskDisplay.pillClass]}
                  data-testid={`activity-task-status-${task.taskId}`}
                  data-conflict-lifecycle={taskDisplay.conflictLifecycle ?? ''}
                >
                  {taskDisplay.label}
                </span>
              </div>
              <div class="task-item-meta">
                <span class="task-op-type">{task.operationType}</span>
                <span class="task-duration">{formatActivityDuration(task.durationMs)}</span>
              </div>
            </button>
          {/each}
        </aside>

        <!-- 右侧选中任务详情、状态徽章、取消按钮与分色实时日志流 -->
        {#if effectiveSelectedTask && selectedTaskDisplay}
          <div
            class="activity-detail"
            data-testid="activity-detail"
            data-selected-task-id={effectiveSelectedTask.taskId}
            data-selected-task-status={effectiveSelectedTask.status}
            data-conflict-lifecycle={selectedTaskDisplay.conflictLifecycle ?? ''}
            data-selected-task-cancelling={effectiveSelectedTask.cancelling ? 'true' : 'false'}
          >
            <div class="activity-detail-bar">
              <div class="detail-title-group">
                <strong class="detail-title" data-testid="activity-detail-title">
                  {effectiveSelectedTask.title}
                </strong>
                <span class="detail-op-chip" data-testid="activity-detail-operation-type">
                  {effectiveSelectedTask.operationType}
                </span>
                <span
                  class={['status-pill', selectedTaskDisplay.pillClass]}
                  data-testid="activity-detail-status"
                  data-conflict-lifecycle={selectedTaskDisplay.conflictLifecycle ?? ''}
                >
                  {selectedTaskDisplay.label}
                </span>
                <span class="detail-duration" data-testid="activity-detail-duration">
                  耗时 {formatActivityDuration(effectiveSelectedTask.durationMs)}
                </span>
                {#if effectiveSelectedTask.phase}
                  <span class="detail-phase" data-testid="activity-detail-phase">
                    {effectiveSelectedTask.phase}
                    {#if effectiveSelectedTask.percent !== null}
                      ({effectiveSelectedTask.percent}%)
                    {/if}
                  </span>
                {/if}
              </div>

              {#if showCancelSelectedButton}
                <button
                  type="button"
                  class="activity-btn activity-btn-danger"
                  data-testid="activity-cancel-button"
                  disabled={!canCancelSelected}
                  aria-disabled={!canCancelSelected ? 'true' : undefined}
                  aria-busy={effectiveSelectedTask.cancelling ? 'true' : undefined}
                  title={effectiveSelectedTask.cancelling
                    ? '正在请求取消操作，请等待底层操作完成并重扫状态'
                    : '取消当前正在执行的操作'}
                  onclick={handleCancelClick}
                >
                  {effectiveSelectedTask.cancelling ? '正在取消...' : '取消操作'}
                </button>
              {/if}
            </div>

            {#if effectiveSelectedTask.errorSummary}
              <div
                class={[
                  'activity-error-banner',
                  effectiveSelectedTask.status === 'conflict' &&
                    selectedTaskDisplay.conflictLifecycle === 'active_conflict' &&
                    'activity-conflict-banner',
                  effectiveSelectedTask.status === 'conflict' &&
                    selectedTaskDisplay.conflictLifecycle === 'pending_continue' &&
                    'activity-pending-continue-banner',
                  effectiveSelectedTask.status === 'conflict' &&
                    selectedTaskDisplay.conflictLifecycle === 'resolved_history' &&
                    'activity-resolved-conflict-banner',
                ]}
                role={effectiveSelectedTask.status === 'conflict' ? 'status' : 'alert'}
                data-testid="activity-error-summary"
                data-error-code={effectiveSelectedTask.errorCode ?? ''}
                data-task-status={effectiveSelectedTask.status}
                data-conflict-lifecycle={selectedTaskDisplay.conflictLifecycle ?? ''}
              >
                {#if effectiveSelectedTask.status === 'conflict'}
                  {#if selectedTaskDisplay.conflictLifecycle === 'active_conflict'}
                    <strong class="error-code">[冲突待解决]</strong>
                  {:else if selectedTaskDisplay.conflictLifecycle === 'pending_continue'}
                    <strong class="error-code">[冲突已解决·待继续]</strong>
                  {:else}
                    <strong class="error-code">[历史冲突·已恢复]</strong>
                  {/if}
                {:else if effectiveSelectedTask.errorCode}
                  <strong class="error-code">[{effectiveSelectedTask.errorCode}]</strong>
                {/if}
                <span>{effectiveSelectedTask.errorSummary}</span>
              </div>
            {/if}

            {#if effectiveSelectedTask.truncatedLineCount > 0}
              <p class="activity-truncated-note" data-testid="activity-truncated-note">
                已省略更早的 {effectiveSelectedTask.truncatedLineCount} 行输出以保护内存
              </p>
            {/if}

            <div
              class="activity-log-viewport activity-log-selectable"
              role="log"
              aria-live="polite"
              aria-label="实时命令与钩子输出日志"
              data-testid="activity-log-viewport"
            >
              {#if effectiveSelectedTask.lines.length === 0}
                <p class="activity-log-empty" data-testid="activity-log-empty">
                  {effectiveSelectedTask.status === 'running'
                    ? '等待输出流到达...'
                    : '本次操作未产生终端输出。'}
                </p>
              {:else}
                {#each effectiveSelectedTask.lines as line (line.id)}
                  <div
                    class={['activity-log-line', `activity-log-line-${line.stream}`]}
                    data-testid="activity-log-line"
                    data-stream={line.stream}
                    data-seq={line.seq}
                  >
                    <span class="log-stream-tag">{line.stream}</span>
                    <span class="log-line-text">{line.text}</span>
                  </div>
                {/each}
              {/if}
            </div>
          </div>
        {/if}
      {/if}
    </div>
  </div>
{/if}

<style>
  .activity-drawer {
    display: flex;
    flex-direction: column;
    width: 100%;
    max-height: calc(var(--toolbar-height) * 6);
    background: var(--bg-panel);
    color: var(--text-primary);
    border-top: var(--space-hairline) solid var(--border-strong);
    font-family: var(--font-sans);
    font-size: var(--font-size-sm);
    line-height: var(--line-height-base);
    flex-shrink: 0;
  }

  .activity-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    padding: var(--space-1) var(--space-3);
    background: var(--bg-toolbar);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
  }

  .activity-header-left,
  .activity-header-actions {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    min-width: 0;
  }

  .activity-heading {
    font-size: var(--font-size-sm);
    font-weight: 600;
    white-space: nowrap;
  }

  .activity-badge {
    display: inline-flex;
    align-items: center;
    padding: 0 var(--space-2);
    border-radius: var(--radius-pill);
    background: var(--bg-surface);
    color: var(--text-secondary);
    font-size: var(--font-size-xs);
    font-weight: 600;
    white-space: nowrap;
  }

  .activity-badge-running {
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
  }

  .activity-badge-failed {
    background: var(--status-error-bg);
    color: var(--status-error-text);
  }

  .activity-badge-conflict {
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
  }

  .activity-badge-pending-continue {
    background: var(--bg-selected);
    color: var(--accent-primary);
  }

  .activity-non-modal-hint {
    color: var(--text-muted);
    font-size: var(--font-size-xs);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .activity-btn {
    padding: var(--space-half) var(--space-2);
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

  .activity-btn:hover:not(:disabled) {
    background: var(--bg-surface-hover);
  }

  .activity-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .activity-btn:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }

  .activity-btn-danger {
    background: var(--status-error-bg);
    color: var(--status-error-text);
    border-color: var(--status-error-text);
  }

  .activity-body {
    display: flex;
    flex: 1;
    min-height: var(--composer-min-height);
    overflow: hidden;
  }

  .activity-empty {
    margin: 0;
    padding: var(--space-3);
    color: var(--text-muted);
    font-size: var(--font-size-sm);
  }

  .activity-task-list {
    width: var(--sidebar-width);
    min-width: var(--sidebar-min-width);
    border-right: var(--space-hairline) solid var(--border-subtle);
    background: var(--bg-sidebar);
    overflow-y: auto;
    display: flex;
    flex-direction: column;
    gap: var(--space-half);
    padding: var(--space-1);
    flex-shrink: 0;
  }

  .activity-task-item {
    display: flex;
    flex-direction: column;
    gap: var(--space-half);
    width: 100%;
    text-align: left;
    padding: var(--space-1) var(--space-2);
    border: var(--space-hairline) solid transparent;
    border-radius: var(--radius-sm);
    background: transparent;
    color: var(--text-primary);
    cursor: pointer;
  }

  .activity-task-item:hover {
    background: var(--bg-surface-hover);
  }

  .activity-task-item:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .activity-task-item-selected {
    background: var(--bg-selected);
    border-color: var(--accent-primary);
  }

  .task-item-top,
  .task-item-meta {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-1);
  }

  .task-item-title {
    font-size: var(--font-size-xs);
    font-weight: 600;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .task-item-meta {
    font-size: var(--font-size-xs);
    color: var(--text-muted);
    font-family: var(--font-mono);
  }

  .task-op-type,
  .task-duration {
    white-space: nowrap;
  }

  .activity-detail {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: column;
    overflow: hidden;
  }

  .activity-detail-bar {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    padding: var(--space-1) var(--space-3);
    background: var(--bg-surface);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
  }

  .detail-title-group {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-2);
    min-width: 0;
  }

  .detail-title {
    font-size: var(--font-size-sm);
    font-weight: 600;
  }

  .detail-op-chip {
    padding: 0 var(--space-1);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-panel);
    color: var(--text-secondary);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
  }

  .detail-duration,
  .detail-phase {
    color: var(--text-secondary);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
  }

  .status-pill {
    display: inline-flex;
    align-items: center;
    padding: 0 var(--space-2);
    border-radius: var(--radius-pill);
    font-size: var(--font-size-xs);
    font-weight: 600;
    white-space: nowrap;
  }

  .status-pill-running {
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
  }

  .status-pill-completed {
    background: var(--status-success-bg);
    color: var(--status-success-text);
  }

  .status-pill-conflict {
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
  }

  .status-pill-pending-continue {
    background: var(--bg-selected);
    color: var(--accent-primary);
  }

  .status-pill-resolved-conflict {
    background: var(--bg-surface-hover);
    color: var(--text-secondary);
  }

  .status-pill-failed {
    background: var(--status-error-bg);
    color: var(--status-error-text);
  }

  .status-pill-cancelled {
    background: var(--bg-surface-hover);
    color: var(--text-secondary);
  }

  .activity-error-banner {
    display: flex;
    align-items: baseline;
    gap: var(--space-1);
    padding: var(--space-1) var(--space-3);
    background: var(--status-error-bg);
    color: var(--status-error-text);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
    font-size: var(--font-size-xs);
  }

  .activity-conflict-banner {
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
  }

  .activity-pending-continue-banner {
    background: var(--bg-selected);
    color: var(--accent-primary);
  }

  .activity-resolved-conflict-banner {
    background: var(--bg-surface);
    color: var(--text-secondary);
  }

  .error-code {
    font-family: var(--font-mono);
    white-space: nowrap;
  }

  .activity-truncated-note {
    margin: 0;
    padding: var(--space-half) var(--space-3);
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
    font-size: var(--font-size-xs);
  }

  .activity-log-viewport {
    flex: 1;
    overflow-y: auto;
    padding: var(--space-2) var(--space-3);
    background: var(--bg-panel);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    display: flex;
    flex-direction: column;
    gap: var(--space-half);
  }

  .activity-log-selectable {
    user-select: text;
    -webkit-user-select: text;
  }

  .activity-log-empty {
    margin: 0;
    color: var(--text-muted);
    font-family: var(--font-sans);
  }

  .activity-log-line {
    display: flex;
    align-items: flex-start;
    gap: var(--space-2);
    padding: var(--space-half) var(--space-1);
    border-radius: var(--radius-sm);
    word-break: break-word;
    white-space: pre-wrap;
  }

  .activity-log-line-stdout {
    color: var(--text-primary);
    background: transparent;
  }

  .activity-log-line-stderr {
    color: var(--status-error-text);
    background: var(--status-error-bg);
  }

  .activity-log-line-system {
    color: var(--text-secondary);
    background: var(--bg-surface);
  }

  .log-stream-tag {
    text-transform: uppercase;
    font-weight: 600;
    color: var(--text-muted);
    flex-shrink: 0;
  }

  .activity-log-line-stderr .log-stream-tag {
    color: var(--status-error-text);
  }

  .log-line-text {
    flex: 1;
    min-width: 0;
  }
</style>
