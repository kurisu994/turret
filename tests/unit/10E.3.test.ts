import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { render } from 'svelte/server';
import { afterEach, describe, expect, it, vi } from 'vitest';
import {
  TAURI_ACTION_EVENT_NAME,
  getActionById,
  type ActionDispatchResult,
  type ActionRuntimeContext,
} from '$lib/actions';
import {
  IPC_COMMANDS,
  createIpcChannel,
  emitLocalIpcEvent,
  getActiveIpcChannelCount,
  normalizeCommandError,
  setIpcTransportAdapter,
  type AllowedActions,
  type CommandError,
  type FileStatusEntry,
  type IpcChannelLike,
  type IpcEventEnvelope,
  type IpcStreamFrame,
  type RepoSnapshot,
} from '$lib/ipc';
import {
  CURRENT_DELIVERED_WAVES,
  PRODUCTION_DELIVERED_WAVES,
  actionsStore,
  createActionsStore,
  isActionDeliveredInProduction,
  type ActionsStore,
  type LocalActionHandler,
} from '$stores/actions.svelte';
import { REPO_COMMIT_HOOK_OUTPUT_EVENT, type CommitHookOutputEvent } from '$stores/draft.svelte';
import {
  createFocusStore,
  evaluateActionContextEligibility,
  type DeliveredWavesOption,
  type KeyboardEventLike,
  type KeyboardPlatform,
} from '$stores/focus.svelte';
import { createRepoStore } from '$stores/repo.svelte';
import Toolbar from '../../src/components/toolbar/Toolbar.svelte';
import * as ToolbarModule from '../../src/components/toolbar/Toolbar.svelte';
import Activity from '../../src/components/toolbar/Activity.svelte';
import * as ActivityModule from '../../src/components/toolbar/Activity.svelte';
import * as FileListModule from '../../src/components/working-copy/FileList.svelte';

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const REPO_ROOT = path.resolve(__dirname, '../..');

/**
 * 以兼容 tsc --noEmit 与 svelte-check 的方式读取 .svelte 组件 <script module> 导出值
 */
function readModuleExport<T>(mod: object, exportName: string): T {
  if (!(exportName in mod)) {
    throw new Error(`Expected module export "${exportName}" to exist`);
  }
  const candidate: unknown = Reflect.get(mod, exportName);
  const widened: unknown = candidate;
  return widened as T;
}

// ── 与 Toolbar.svelte <script module> 对齐的契约类型 ──
type ToolbarActionSource = 'toolbar_button' | 'keyboard' | 'native_menu' | 'programmatic';

type ToolbarActionSkipReason =
  | 'not_found'
  | 'not_implemented'
  | 'no_handler'
  | 'no_repo'
  | 'no_selection'
  | 'no_staged_changes'
  | 'no_unstaged_changes'
  | 'no_active_operation'
  | 'no_upstream'
  | 'busy'
  | 'in_flight'
  | 'scope_mismatch'
  | 'disabled_in_text_input'
  | 'yielded_to_text_input'
  | 'deduplicated'
  | 'inactive_window'
  | 'repo_mismatch'
  | 'stale_generation'
  | 'handler_error'
  | 'disposed';

interface ToolbarRepoSummary {
  hasRepo: boolean;
  repoId: string | null;
  repoName: string;
  worktreePath: string | null;
  headLabel: string | null;
  headKind: RepoSnapshot['headKind'] | null;
  operationKind: RepoSnapshot['operationKind'];
  operationLabel: string | null;
  conflictCount: number;
}

interface ToolbarButtonDescriptor {
  actionId: string;
  label: string;
  title: string;
  shortcutLabel: string | null;
  enabled: boolean;
  disabledReason: ToolbarActionSkipReason | null;
  disabledHint: string | null;
  inFlight: boolean;
  implemented: boolean;
  plannedWave: string;
  cancellable: boolean;
  testId: string;
}

interface ToolbarActionEnablement {
  enabled: boolean;
  implemented: boolean;
  reason: ToolbarActionSkipReason | null;
}

interface ToolbarDispatchMeta {
  invocationId?: string | null;
  eventKey?: string | null;
  targetRepoId?: string | null;
  expectedGeneration?: number | null;
  isWindowActive?: boolean;
  contextOverride?: Partial<ActionRuntimeContext>;
  platform?: KeyboardPlatform;
}

interface ToolbarDispatchOutcome {
  actionId: string;
  source: ToolbarActionSource;
  executed: boolean;
  deduplicated: boolean;
  reason?: ToolbarActionSkipReason;
  error?: CommandError;
}

interface ToolbarControllerState {
  inFlightActionIds: readonly string[];
  lastDispatch: ToolbarDispatchOutcome | null;
  lastError: CommandError | null;
  dispatchCountByAction: Readonly<Record<string, number>>;
  nativeMenuBound: boolean;
  disposed: boolean;
}

interface ToolbarControllerOptions {
  actions?: ActionsStore;
  getContext?: () => ActionRuntimeContext;
  getActiveRepoId?: () => string | null;
  getRepoGeneration?: () => number;
  isWindowActive?: () => boolean;
  subscribeEvent?: <T = unknown>(
    eventName: string,
    handler: (envelope: IpcEventEnvelope<T>) => void,
  ) => Promise<() => void>;
  deliveredWaves?: DeliveredWavesOption;
  dedupWindowMs?: number;
  now?: () => number;
  platform?: KeyboardPlatform;
  bindStoreImmediately?: boolean;
  onOpenRepo?: LocalActionHandler;
  onRefreshRepo?: LocalActionHandler;
}

interface ToolbarNativeMenuEventOptions {
  contextOverride?: Partial<ActionRuntimeContext>;
  activeRepoId?: string | null;
  expectedGeneration?: number | null;
  isWindowActive?: boolean;
}

interface ToolbarController {
  getState(): ToolbarControllerState;
  getContext(override?: Partial<ActionRuntimeContext>): ActionRuntimeContext;
  getDispatchCount(actionId: string): number;
  isActionInFlight(actionId: string): boolean;
  hasHandler(actionId: string): boolean;
  subscribe(listener: (state: ToolbarControllerState) => void): () => void;
  registerActionHandler(actionId: string, handler: LocalActionHandler): () => void;
  bindActionsStore(store: ActionsStore): () => void;
  evaluateAction(
    actionId: string,
    options?: {
      contextOverride?: Partial<ActionRuntimeContext>;
      enforceFocusScope?: boolean;
      isShortcut?: boolean;
    },
  ): ToolbarActionEnablement;
  getButtonDescriptors(options?: {
    contextOverride?: Partial<ActionRuntimeContext>;
    platform?: KeyboardPlatform;
  }): ToolbarButtonDescriptor[];
  dispatch(
    actionId: string,
    source: ToolbarActionSource,
    meta?: ToolbarDispatchMeta,
  ): Promise<ToolbarDispatchOutcome>;
  triggerFromButton(
    actionId: string,
    meta?: ToolbarDispatchMeta,
  ): Promise<ToolbarDispatchOutcome>;
  handleKeyDown(
    event: KeyboardEventLike,
    options?: {
      platform?: KeyboardPlatform;
      contextOverride?: Partial<ActionRuntimeContext>;
    },
  ): Promise<ToolbarDispatchOutcome | null>;
  handleNativeMenuEvent(
    envelope: IpcEventEnvelope<unknown>,
    options?: ToolbarNativeMenuEventOptions,
  ): Promise<ToolbarDispatchOutcome | null>;
  bindNativeMenuEvents(actionIds?: readonly string[]): Promise<() => void>;
  clearError(): void;
  dispose(): void;
}

// ── 与 Activity.svelte <script module> 对齐的契约类型 ──
type ActivityTaskStatus = 'running' | 'completed' | 'conflict' | 'failed' | 'cancelled';
type ActivityOutputStream = 'stdout' | 'stderr' | 'system';

interface ActivityOutputLine {
  id: string;
  seq: number;
  stream: ActivityOutputStream;
  text: string;
  timestampMs: number;
}

interface ActivityTaskRecord {
  taskId: string;
  operationId: string;
  requestId: string | null;
  repoId: string | null;
  title: string;
  operationType: string;
  status: ActivityTaskStatus;
  cancellable: boolean;
  cancelling: boolean;
  phase: string | null;
  percent: number | null;
  startedAtMs: number;
  finishedAtMs: number | null;
  durationMs: number;
  lines: readonly ActivityOutputLine[];
  truncatedLineCount: number;
  errorSummary: string | null;
  errorCode: CommandError['code'] | null;
  exitCode: number | null;
  subscriptionActive: boolean;
}

interface ActivityTaskSummary {
  runningCount: number;
  conflictCount: number;
  failedCount: number;
  completedCount: number;
  cancelledCount: number;
  totalCount: number;
  activeTitle: string | null;
  hasRunning: boolean;
  hasConflict: boolean;
  hasFailure: boolean;
}

interface StartActivityTaskInput {
  taskId?: string;
  operationId?: string;
  requestId?: string | null;
  repoId?: string | null;
  title: string;
  operationType: string;
  cancellable?: boolean;
  backendCancellable?: boolean;
  phase?: string | null;
  startedAtMs?: number;
  onCancel?: (task: ActivityTaskRecord) => void | Promise<void>;
  select?: boolean;
}

interface ActivityControllerState {
  tasks: readonly ActivityTaskRecord[];
  selectedTaskId: string | null;
  summary: ActivityTaskSummary;
  activeSubscriptionCount: number;
  disposed: boolean;
}

interface ActivityControllerOptions {
  maxLinesPerTask?: number;
  maxTasks?: number;
  now?: () => number;
  onCancelTask?: (task: ActivityTaskRecord) => void | Promise<void>;
}

interface ActivityController {
  getState(): ActivityControllerState;
  getTask(taskId: string): ActivityTaskRecord | null;
  getTaskByOperationId(operationId: string): ActivityTaskRecord | null;
  getSelectedTask(): ActivityTaskRecord | null;
  getSummary(): ActivityTaskSummary;
  getActiveSubscriptionCount(taskId?: string): number;
  canCancel(taskId: string, hasOverrideHandler?: boolean): boolean;
  subscribe(listener: (state: ActivityControllerState) => void): () => void;
  startTask(input: StartActivityTaskInput): ActivityTaskRecord;
  selectTask(taskId: string | null): boolean;
  appendOutput(
    taskId: string,
    input: {
      stream: ActivityOutputStream;
      text: string;
      seq?: number;
      timestampMs?: number;
    },
  ): boolean;
  updateProgress(
    taskId: string,
    progress: {
      phase?: string | null;
      percent?: number | null;
      message?: string | null;
      seq?: number;
    },
  ): boolean;
  ingestStreamFrame(taskId: string, frame: IpcStreamFrame): boolean;
  ingestHookOutputEvent(
    envelope: IpcEventEnvelope<CommitHookOutputEvent & { stream?: ActivityOutputStream }>,
  ): boolean;
  bindTaskCleanup(taskId: string, cleanup: () => void): () => void;
  bindSelectionCleanup(cleanup: () => void): () => void;
  attachIpcChannel(taskId: string, channel: IpcChannelLike<IpcStreamFrame>): () => void;
  subscribeTaskIpcEvent<T = unknown>(
    taskId: string,
    eventName: string,
    handler: (envelope: IpcEventEnvelope<T>) => void,
  ): Promise<() => void>;
  completeTask(
    taskId: string,
    options?: { message?: string | null; exitCode?: number | null; finishedAtMs?: number },
  ): boolean;
  markConflict(
    taskId: string,
    error: CommandError | string | unknown,
    options?: { message?: string | null; exitCode?: number | null; finishedAtMs?: number },
  ): boolean;
  failTask(
    taskId: string,
    error: CommandError | string | unknown,
    options?: { exitCode?: number | null; finishedAtMs?: number },
  ): boolean;
  markCancelled(
    taskId: string,
    options?: {
      message?: string | null;
      finishedAtMs?: number;
      stateVersion?: number | null;
    },
  ): boolean;
  requestCancel(
    taskId: string,
    overrideHandler?: (task: ActivityTaskRecord) => void | Promise<void>,
  ): Promise<boolean>;
  clearFinishedTasks(): number;
  dispose(): void;
}

// ── FileList 交互函数（用于验证活动操作进行中不锁死工作区文件浏览与选择） ──
type FileListVisibleRow =
  | {
      kind: 'dir';
      id: string;
      dirPath: string;
      name: string;
      depth: number;
      parentId: string | null;
      expanded: boolean;
      fileCount: number;
      conflictCount: number;
    }
  | {
      kind: 'file';
      id: string;
      repoPath: string;
      displayPath: string;
      name: string;
      dirPath: string;
      depth: number;
      parentId: string | null;
      entry: FileStatusEntry;
      checkboxState: 'checked' | 'indeterminate' | 'unchecked';
    };

type FileListKeyAction =
  | { type: 'select'; rowId: string; repoPath: string | null }
  | { type: 'toggle_stage'; entry: FileStatusEntry; intent: 'stage' | 'unstage' }
  | { type: 'expand_dir'; dirPath: string }
  | { type: 'collapse_dir'; dirPath: string }
  | { type: 'toggle_dir'; dirPath: string }
  | { type: 'none' };

// 读取 Toolbar / Activity / FileList 模块导出
const TOOLBAR_ACTION_IDS = readModuleExport<Readonly<Record<string, string>>>(
  ToolbarModule,
  'TOOLBAR_ACTION_IDS',
);
const buildToolbarRepoSummary = readModuleExport<
  (snapshot: RepoSnapshot | null) => ToolbarRepoSummary
>(ToolbarModule, 'buildToolbarRepoSummary');
const evaluateToolbarActionEnablement = readModuleExport<
  (
    actionId: string,
    ctx: ActionRuntimeContext,
    options?: {
      deliveredWaves?: DeliveredWavesOption;
      inFlightActionIds?: ReadonlySet<string>;
      hasHandler?: boolean;
      enforceFocusScope?: boolean;
      isShortcut?: boolean;
    },
  ) => ToolbarActionEnablement
>(ToolbarModule, 'evaluateToolbarActionEnablement');
const parseNativeMenuActionPayload = readModuleExport<
  (
    eventName: string,
    payload: unknown,
  ) => { actionId: string; repoId: string | null; invocationId: string | null } | null
>(ToolbarModule, 'parseNativeMenuActionPayload');
const createToolbarController = readModuleExport<
  (options?: ToolbarControllerOptions) => ToolbarController
>(ToolbarModule, 'createToolbarController');
const invokeOpenRepo = readModuleExport<(path: string) => Promise<RepoSnapshot>>(
  ToolbarModule,
  'invokeOpenRepo',
);
const invokeRefreshRepoSnapshot = readModuleExport<
  (repoId: string) => Promise<RepoSnapshot>
>(ToolbarModule, 'invokeRefreshRepoSnapshot');
const sanitizeToolbarError = readModuleExport<(error: CommandError) => CommandError>(
  ToolbarModule,
  'sanitizeToolbarError',
);
const shouldAcceptAsyncRepoSnapshot = readModuleExport<
  (params: {
    requestedRepoId: string;
    currentRepoId: string | null;
    capturedGeneration: number;
    currentGeneration: number;
    capturedStateVersion?: number;
    receivedSnapshot: RepoSnapshot | null | undefined;
    disposed?: boolean;
  }) => boolean
>(ToolbarModule, 'shouldAcceptAsyncRepoSnapshot');

const redactActivityText = readModuleExport<(raw: string) => string>(
  ActivityModule,
  'redactActivityText',
);
const redactCommandError = readModuleExport<(error: CommandError) => CommandError>(
  ActivityModule,
  'redactCommandError',
);
const formatActivityDuration = readModuleExport<(durationMs: number) => string>(
  ActivityModule,
  'formatActivityDuration',
);
const createActivityController = readModuleExport<
  (options?: ActivityControllerOptions) => ActivityController
>(ActivityModule, 'createActivityController');
const BACKEND_OPERATION_CANCEL_PREFIX = readModuleExport<string>(
  ActivityModule,
  'BACKEND_OPERATION_CANCEL_PREFIX',
);

const flattenVisibleFileItems = readModuleExport<
  (
    files: readonly FileStatusEntry[],
    viewMode: 'tree' | 'flat',
    collapsedDirs?: ReadonlySet<string> | readonly string[],
  ) => FileListVisibleRow[]
>(FileListModule, 'flattenVisibleFileItems');
const resolveFileListKeyAction = readModuleExport<
  (
    rows: readonly FileListVisibleRow[],
    currentRowId: string | null,
    event: KeyboardEventLike,
    options?: {
      selectedPath?: string | null;
      hasRepo?: boolean;
      allowedActions?: AllowedActions;
      isBusy?: boolean;
    },
  ) => FileListKeyAction
>(FileListModule, 'resolveFileListKeyAction');

function makeSnapshot(overrides: Partial<RepoSnapshot> = {}): RepoSnapshot {
  const defaultAllowed: AllowedActions = {
    hasStagedChanges: true,
    canCommit: true,
    canStage: true,
    canUnstage: true,
    canContinueOperation: false,
    canSkipOperation: false,
    canAbortOperation: false,
    canCreateBranchAtHead: true,
  };

  return {
    repoId: 'repo-10e3',
    worktreePath: '/Users/dev/projects/turret-demo',
    gitDirPath: '/Users/dev/projects/turret-demo/.git',
    stateVersion: 4,
    indexVersion: 2,
    headKind: 'Normal',
    headBranch: 'feature/toolbar-activity',
    headOid: 'a1b2c3d4e5f60718293a4b5c6d7e8f9012345678',
    operationKind: 'None',
    operationStep: null,
    operationTotal: null,
    conflictCount: 0,
    conflictedPaths: [],
    files: [
      {
        repoPath: 'src/components/toolbar/Toolbar.svelte',
        displayPath: 'src/components/toolbar/Toolbar.svelte',
        indexStatus: 'Unmodified',
        worktreeStatus: 'Modified',
        oldPath: null,
        isConflicted: false,
      },
      {
        repoPath: 'src/components/toolbar/Activity.svelte',
        displayPath: 'src/components/toolbar/Activity.svelte',
        indexStatus: 'Added',
        worktreeStatus: 'Unmodified',
        oldPath: null,
        isConflicted: false,
      },
      {
        repoPath: 'README.md',
        displayPath: 'README.md',
        indexStatus: 'Modified',
        worktreeStatus: 'Modified',
        oldPath: null,
        isConflicted: false,
      },
    ],
    ...overrides,
    allowedActions: {
      ...defaultAllowed,
      ...(overrides.allowedActions ?? {}),
    },
  };
}

function makeContext(overrides: Partial<ActionRuntimeContext> = {}): ActionRuntimeContext {
  return {
    focusScope: 'working_copy',
    isTextInputFocused: false,
    hasRepo: true,
    hasSelection: true,
    hasStagedChanges: true,
    hasUnstagedChanges: true,
    hasActiveOperation: false,
    hasUpstream: true,
    isBusy: false,
    ...overrides,
  };
}

function createKeyEvent(
  overrides: Partial<KeyboardEventLike> & { key: string },
): { event: KeyboardEventLike; wasPrevented: () => boolean } {
  let prevented = overrides.defaultPrevented ?? false;
  const event: KeyboardEventLike = {
    key: overrides.key,
    code: overrides.code,
    metaKey: overrides.metaKey ?? false,
    ctrlKey: overrides.ctrlKey ?? false,
    altKey: overrides.altKey ?? false,
    shiftKey: overrides.shiftKey ?? false,
    repeat: overrides.repeat ?? false,
    defaultPrevented: overrides.defaultPrevented ?? false,
    preventDefault() {
      prevented = true;
      overrides.preventDefault?.();
    },
  };
  return { event, wasPrevented: () => prevented };
}

/** 按 data-testid 提取单个 HTML 起始标签，避免受属性顺序影响 */
function extractTagByTestId(html: string, testId: string): string {
  const escaped = testId.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
  const match = new RegExp(`<[^>]*data-testid="${escaped}"[^>]*>`).exec(html);
  expect(match, `Expected element with data-testid="${testId}"`).not.toBeNull();
  return match?.[0] ?? '';
}

/**
 * 测试专用受控 ActionsStore 包装器：
 * 在不修改 10P 冻结 src/stores/actions.svelte.ts 的前提下显式放行指定波次（如 10E.3 / 11C.3），
 * 验证 ToolbarController 经 actionsStore.dispatchAction 同源分发与防双触发。
 */
function createTestActionsStoreWithWaves(extraWaves: readonly string[]): ActionsStore {
  const base = createActionsStore();
  const allowedWaves = new Set<string>([...CURRENT_DELIVERED_WAVES, ...extraWaves]);
  const handlers = new Map<string, LocalActionHandler>();
  let lastDispatchedAction: string | null = null;
  let lastDispatchResult: ActionDispatchResult | null = null;

  const fallbackCtx = (): ActionRuntimeContext => ({
    focusScope: base.activeFocusScope,
    isTextInputFocused: base.isTextInputFocused,
    hasRepo: false,
    hasSelection: false,
    hasStagedChanges: false,
    hasUnstagedChanges: false,
    hasActiveOperation: false,
    hasUpstream: false,
    isBusy: false,
  });

  return {
    get activeFocusScope() {
      return base.activeFocusScope;
    },
    get isTextInputFocused() {
      return base.isTextInputFocused;
    },
    get checkedActionIds() {
      return base.checkedActionIds;
    },
    get lastDispatchedAction() {
      return lastDispatchedAction ?? base.lastDispatchedAction;
    },
    get lastDispatchResult() {
      return lastDispatchResult ?? base.lastDispatchResult;
    },
    setFocusState: base.setFocusState,
    registerHandler(actionId: string, handler: LocalActionHandler): () => void {
      const unregBase = base.registerHandler(actionId, handler);
      handlers.set(actionId, handler);
      return () => {
        unregBase();
        if (handlers.get(actionId) === handler) {
          handlers.delete(actionId);
        }
      };
    },
    hasHandler: base.hasHandler,
    getHandler: base.getHandler,
    getRegisteredActionIds: base.getRegisteredActionIds,
    setChecked: base.setChecked,
    canExecute(actionId: string, ctx: ActionRuntimeContext = fallbackCtx()): boolean {
      const action = getActionById(actionId);
      if (!action) {
        return false;
      }
      if (CURRENT_DELIVERED_WAVES.has(action.implementedInWave)) {
        return base.canExecute(actionId, ctx);
      }
      if (!allowedWaves.has(action.implementedInWave)) {
        return false;
      }
      return evaluateActionContextEligibility(action, ctx).eligible && handlers.has(actionId);
    },
    isChecked: base.isChecked,
    async dispatchAction(
      actionId: string,
      ctx: ActionRuntimeContext = fallbackCtx(),
    ): Promise<ActionDispatchResult> {
      const action = getActionById(actionId);
      if (!action || CURRENT_DELIVERED_WAVES.has(action.implementedInWave)) {
        const res = await base.dispatchAction(actionId, ctx);
        lastDispatchResult = res;
        if (res.executed) {
          lastDispatchedAction = actionId;
        }
        return res;
      }
      if (!allowedWaves.has(action.implementedInWave)) {
        const res: ActionDispatchResult = {
          actionId,
          executed: false,
          reason: 'not_implemented',
        };
        lastDispatchResult = res;
        return res;
      }
      if (!evaluateActionContextEligibility(action, ctx).eligible) {
        const res: ActionDispatchResult = {
          actionId,
          executed: false,
          reason: 'disabled',
        };
        lastDispatchResult = res;
        return res;
      }
      const handler = handlers.get(actionId);
      if (!handler) {
        const res: ActionDispatchResult = {
          actionId,
          executed: false,
          reason: 'no_handler',
        };
        lastDispatchResult = res;
        return res;
      }
      try {
        await handler(ctx);
      } catch (err) {
        const res: ActionDispatchResult = {
          actionId,
          executed: false,
          reason: 'handler_error',
          error: normalizeCommandError(err),
        };
        lastDispatchResult = res;
        return res;
      }
      lastDispatchedAction = actionId;
      const ok: ActionDispatchResult = { actionId, executed: true };
      lastDispatchResult = ok;
      return ok;
    },
    handleKeyDown: base.handleKeyDown,
  };
}

afterEach(() => {
  setIpcTransportAdapter(null);
});

describe('10E.3 Toolbar 本地打开仓库、手动刷新路由与摘要渲染（a01 / a14）', () => {
  it('严格对齐 ACTION_CATALOG 的 file.open_repo 与 repo.refresh 动作 ID、事件名与双端快捷键，并正确通过 IPC 读写快照', async () => {
    expect(TOOLBAR_ACTION_IDS.OPEN_REPO).toBe('file.open_repo');
    expect(TOOLBAR_ACTION_IDS.REFRESH).toBe('repo.refresh');

    const openAction = getActionById('file.open_repo');
    const refreshAction = getActionById('repo.refresh');
    expect(openAction?.implementedInWave).toBe('10E.3');
    expect(openAction?.eventId).toBe('turret:action:file/open_repo');
    expect(openAction?.macosShortcut).toBe('Cmd+O');
    expect(openAction?.windowsShortcut).toBe('Ctrl+Shift+O');
    expect(openAction?.enabledWhen.requiresRepo).toBe(false);

    expect(refreshAction?.implementedInWave).toBe('10E.3');
    expect(refreshAction?.eventId).toBe('turret:action:repo/refresh');
    expect(refreshAction?.macosShortcut).toBe('Cmd+R');
    expect(refreshAction?.windowsShortcut).toBe('F5');
    expect(refreshAction?.enabledWhen.requiresRepo).toBe(true);

    // 注入测试 IPC 传输层验证 repo_open 与 repo_get_snapshot 命令参数及与 repoStore 同步
    const invokedCalls: Array<{ command: string; args?: Record<string, unknown> }> = [];
    const initialSnap = makeSnapshot({ stateVersion: 1, indexVersion: 1 });
    const refreshedSnap = makeSnapshot({ stateVersion: 2, indexVersion: 1 });

    setIpcTransportAdapter({
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        invokedCalls.push({ command, args });
        if (command === IPC_COMMANDS.REPO_OPEN) {
          const widened: unknown = initialSnap;
          return widened as T;
        }
        if (command === IPC_COMMANDS.REPO_GET_SNAPSHOT) {
          const widened: unknown = refreshedSnap;
          return widened as T;
        }
        throw new Error(`Unexpected IPC command: ${command}`);
      },
    });

    const repoStore = createRepoStore();
    let currentClock = 1000;
    const actions = createTestActionsStoreWithWaves(['10E.3']);

    const controller = createToolbarController({
      actions,
      now: () => currentClock,
      getContext: () =>
        makeContext({
          hasRepo: repoStore.hasRepo,
          hasStagedChanges: repoStore.hasStagedChanges,
          hasActiveOperation: repoStore.hasActiveOperation,
          isBusy: repoStore.isBusy,
        }),
      onOpenRepo: async () => {
        const snap = await invokeOpenRepo('/Users/dev/projects/turret-demo');
        const gen = repoStore.selectRepo(snap.repoId);
        repoStore.applySnapshot(snap, { generation: gen });
      },
      onRefreshRepo: async () => {
        if (!repoStore.activeRepoId) {
          return;
        }
        const gen = repoStore.selectionGeneration;
        const token = repoStore.issueReloadToken(repoStore.activeRepoId);
        const snap = await invokeRefreshRepoSnapshot(repoStore.activeRepoId);
        repoStore.applySnapshot(snap, { generation: gen, reloadToken: token });
      },
    });

    // 无仓库时：Refresh 被拒绝，Open Repo 可用
    const refreshBeforeOpen = await controller.triggerFromButton('repo.refresh');
    expect(refreshBeforeOpen.executed).toBe(false);
    expect(refreshBeforeOpen.reason).toBe('no_repo');

    const openRes = await controller.triggerFromButton('file.open_repo');
    expect(openRes.executed).toBe(true);
    expect(repoStore.activeRepoId).toBe('repo-10e3');
    expect(repoStore.stateVersion).toBe(1);

    currentClock += 200;
    const refreshRes = await controller.triggerFromButton('repo.refresh');
    expect(refreshRes.executed).toBe(true);
    expect(repoStore.stateVersion).toBe(2);

    expect(invokedCalls).toEqual([
      {
        command: IPC_COMMANDS.REPO_OPEN,
        args: { path: '/Users/dev/projects/turret-demo' },
      },
      {
        command: IPC_COMMANDS.REPO_GET_SNAPSHOT,
        args: { repoId: 'repo-10e3' },
      },
    ]);

    controller.dispose();
  });

  it('Toolbar.svelte 正确渲染仓库/分支摘要、禁用态可访问属性与活动状态徽章', () => {
    // 1. 无仓库渲染：Open Repo 启用，Refresh 与未交付项禁用
    const noRepoRender = render(Toolbar, {
      props: {
        snapshot: null,
        platform: 'macos',
        activityOpen: false,
        activitySummary: {
          runningCount: 0,
          failedCount: 0,
          activeTitle: null,
          hasRunning: false,
          hasFailure: false,
        },
      },
    });
    expect(noRepoRender.body).toContain('No Repository Open');
    const openBtnNoRepo = extractTagByTestId(noRepoRender.body, 'toolbar-btn-open-repo');
    expect(openBtnNoRepo).not.toContain('disabled=""');
    expect(openBtnNoRepo).toContain('Cmd+O');

    const refreshBtnNoRepo = extractTagByTestId(noRepoRender.body, 'toolbar-btn-refresh');
    expect(refreshBtnNoRepo).toContain('disabled=""');
    expect(refreshBtnNoRepo).toContain('aria-disabled="true"');
    expect(refreshBtnNoRepo).toContain('请先打开本地仓库');

    const fetchBtnNoRepo = extractTagByTestId(noRepoRender.body, 'toolbar-btn-fetch');
    expect(fetchBtnNoRepo).toContain('disabled=""');
    expect(fetchBtnNoRepo).toContain('计划波次 11C.3');

    const activityToggleIdle = extractTagByTestId(
      noRepoRender.body,
      'toolbar-activity-toggle',
    );
    expect(activityToggleIdle).not.toContain('disabled=""');
    expect(activityToggleIdle).toContain('aria-expanded="false"');
    expect(noRepoRender.body).toContain('data-testid="toolbar-activity-idle"');

    // 2. 已打开仓库（Detached + Rebasing + 冲突）且活动进行中
    const activeSnap = makeSnapshot({
      worktreePath: 'C:\\Work\\turret-client\\',
      headKind: 'Detached',
      headBranch: null,
      headOid: 'deadbeef1234567890abcdef1234567890abcdef',
      operationKind: 'Rebasing',
      conflictCount: 2,
    });
    const summary = buildToolbarRepoSummary(activeSnap);
    expect(summary.repoName).toBe('turret-client');
    expect(summary.headLabel).toBe('Detached @ deadbee');
    expect(summary.operationLabel).toBe('Rebasing');
    expect(summary.conflictCount).toBe(2);

    const activeRender = render(Toolbar, {
      props: {
        snapshot: activeSnap,
        platform: 'windows',
        isBusy: true,
        activityOpen: true,
        activitySummary: {
          runningCount: 2,
          failedCount: 1,
          activeTitle: 'Git Commit Hooks',
          hasRunning: true,
          hasFailure: true,
        },
      },
    });
    expect(activeRender.body).toContain('turret-client');
    expect(activeRender.body).toContain('Detached @ deadbee');
    expect(activeRender.body).toContain('Rebasing');
    expect(activeRender.body).toContain('冲突 2');
    expect(activeRender.body).toContain('data-testid="toolbar-activity-running-badge"');
    expect(activeRender.body).toContain('运行中 2');

    const refreshBtnWin = extractTagByTestId(activeRender.body, 'toolbar-btn-refresh');
    expect(refreshBtnWin).toContain('F5');
    expect(refreshBtnWin).not.toContain('disabled=""');

    const activityToggleOpen = extractTagByTestId(
      activeRender.body,
      'toolbar-activity-toggle',
    );
    expect(activityToggleOpen).toContain('aria-expanded="true"');
    expect(activityToggleOpen).toContain('aria-pressed="true"');
    expect(activityToggleOpen).not.toContain('disabled=""');
  });
});

describe('10E.3 同源动作分发与绝不双触发（工具栏按钮 / 快捷键 / 原生菜单，a14）', () => {
  it('按钮、快捷键、原生菜单与 actionsStore 共用同一处理器，短窗跨入口并发/连发严格仅执行一次', async () => {
    let clock = 5_000;
    const actions = createTestActionsStoreWithWaves(['10E.3']);
    const dispatchSpy = vi.spyOn(actions, 'dispatchAction');
    const refreshCalls: string[] = [];
    const openCalls: string[] = [];

    const controller = createToolbarController({
      actions,
      now: () => clock,
      dedupWindowMs: 80,
      platform: 'macos',
      getContext: () => makeContext({ hasRepo: true }),
      onRefreshRepo: () => {
        refreshCalls.push(`refresh@${clock}`);
      },
      onOpenRepo: () => {
        openCalls.push(`open@${clock}`);
      },
    });

    // 1. 原生菜单触发 Cmd+R (repo.refresh)，10ms 后 WebView keydown 又收到同一次 Cmd+R
    const nativeMenuRes = await controller.handleNativeMenuEvent({
      eventName: TAURI_ACTION_EVENT_NAME,
      repoId: 'repo-10e3',
      stateVersion: 4,
      seq: 1,
      payload: { actionId: 'repo.refresh', invocationId: 'inv-cmd-r-1' },
    });
    expect(nativeMenuRes?.executed).toBe(true);
    expect(nativeMenuRes?.deduplicated).toBe(false);
    expect(refreshCalls).toHaveLength(1);
    expect(dispatchSpy).toHaveBeenCalledTimes(1);

    clock += 10;
    const cmdR = createKeyEvent({ key: 'r', code: 'KeyR', metaKey: true });
    const dupKeyRes = await controller.handleKeyDown(cmdR.event);
    expect(dupKeyRes?.executed).toBe(false);
    expect(dupKeyRes?.deduplicated).toBe(true);
    expect(dupKeyRes?.reason).toBe('deduplicated');
    // 刚由原生菜单执行过同类快捷键时，阻止浏览器默认整页重载
    expect(cmdR.wasPrevented()).toBe(true);
    expect(refreshCalls).toHaveLength(1);

    // 2. 反向顺序：快捷键先触发 file.open_repo，15ms 后原生菜单专属事件又到达
    clock += 200;
    const cmdO = createKeyEvent({ key: 'o', code: 'KeyO', metaKey: true });
    const keyOpenRes = await controller.handleKeyDown(cmdO.event);
    expect(keyOpenRes?.executed).toBe(true);
    expect(cmdO.wasPrevented()).toBe(true);
    expect(openCalls).toHaveLength(1);

    clock += 15;
    const lateMenuOpen = await controller.handleNativeMenuEvent({
      eventName: 'turret:action:file/open_repo',
      repoId: null,
      stateVersion: null,
      seq: 2,
      payload: {},
    });
    expect(lateMenuOpen?.executed).toBe(false);
    expect(lateMenuOpen?.deduplicated).toBe(true);
    expect(openCalls).toHaveLength(1);

    // 3. 同一 invocationId 经全局事件与专属事件双广播（即使间隔 500ms 超过时间窗），依然幂等去重
    clock += 500;
    const globalBroadcast = await controller.handleNativeMenuEvent({
      eventName: TAURI_ACTION_EVENT_NAME,
      repoId: 'repo-10e3',
      stateVersion: 4,
      seq: 10,
      payload: { actionId: 'repo.refresh', invocationId: 'inv-dual-channel-99' },
    });
    expect(globalBroadcast?.executed).toBe(true);
    expect(refreshCalls).toHaveLength(2);

    clock += 500;
    const specificBroadcast = await controller.handleNativeMenuEvent({
      eventName: 'turret:action:repo/refresh',
      repoId: 'repo-10e3',
      stateVersion: 4,
      seq: 11,
      payload: { invocationId: 'inv-dual-channel-99' },
    });
    expect(specificBroadcast?.executed).toBe(false);
    expect(specificBroadcast?.deduplicated).toBe(true);
    expect(refreshCalls).toHaveLength(2);

    // 4. 外部直接调用 actionsStore.dispatchAction 后 20ms 内再点工具栏按钮，同样防双触发
    clock += 300;
    const directStoreRes = await actions.dispatchAction(
      'repo.refresh',
      makeContext({ hasRepo: true }),
    );
    expect(directStoreRes.executed).toBe(true);
    expect(refreshCalls).toHaveLength(3);

    clock += 20;
    const immediateBtnRes = await controller.triggerFromButton('repo.refresh');
    expect(immediateBtnRes.executed).toBe(false);
    expect(immediateBtnRes.deduplicated).toBe(true);
    expect(refreshCalls).toHaveLength(3);

    // 5. 超过去重窗口后再次点击按钮，正常执行
    clock += 200;
    const nextBtnRes = await controller.triggerFromButton('repo.refresh');
    expect(nextBtnRes.executed).toBe(true);
    expect(refreshCalls).toHaveLength(4);
    expect(controller.getDispatchCount('repo.refresh')).toBe(4);
    expect(controller.getDispatchCount('file.open_repo')).toBe(1);

    controller.dispose();
  });

  it('在途异步操作期间（in-flight）拒绝按钮、快捷键与原生菜单重复重入，并在绑定原生事件后支持完整端到端派发与卸载解绑', async () => {
    let clock = 10_000;
    let resolveInFlight!: () => void;
    let openRuns = 0;
    let refreshRuns = 0;

    const controller = createToolbarController({
      actions: createActionsStore(),
      now: () => clock,
      dedupWindowMs: 50,
      platform: 'windows',
      getContext: () => makeContext({ hasRepo: true }),
      onOpenRepo: () => {
        openRuns += 1;
      },
      onRefreshRepo: () => {
        refreshRuns += 1;
        return new Promise<void>((resolve) => {
          resolveInFlight = resolve;
        });
      },
    });

    const unbindMenu = await controller.bindNativeMenuEvents();
    expect(controller.getState().nativeMenuBound).toBe(true);

    // 通过原生 IPC 事件总线启动异步刷新
    emitLocalIpcEvent({
      eventName: TAURI_ACTION_EVENT_NAME,
      repoId: 'repo-10e3',
      stateVersion: 4,
      seq: 1,
      payload: { actionId: 'repo.refresh', invocationId: 'inv-inflight-1' },
    });
    await Promise.resolve();

    expect(controller.isActionInFlight('repo.refresh')).toBe(true);
    expect(refreshRuns).toBe(1);

    // 在途期间推进时间超过去重窗，仍被 in_flight 互斥锁彻底拦截
    clock += 500;
    const btnDuringInFlight = await controller.triggerFromButton('repo.refresh');
    expect(btnDuringInFlight.executed).toBe(false);
    expect(btnDuringInFlight.deduplicated).toBe(true);
    expect(btnDuringInFlight.reason).toBe('in_flight');

    const f5DuringInFlight = createKeyEvent({ key: 'F5', code: 'F5' });
    const keyDuringInFlight = await controller.handleKeyDown(f5DuringInFlight.event);
    expect(keyDuringInFlight?.executed).toBe(false);
    expect(keyDuringInFlight?.reason).toBe('in_flight');

    emitLocalIpcEvent({
      eventName: 'turret:action:repo/refresh',
      repoId: 'repo-10e3',
      stateVersion: 4,
      seq: 2,
      payload: {},
    });
    await Promise.resolve();
    expect(refreshRuns).toBe(1);

    // 校验按钮描述符在 in-flight 期间禁用并给出清晰原因
    const descriptors = controller.getButtonDescriptors({ platform: 'windows' });
    const refreshDesc = descriptors.find((d) => d.actionId === 'repo.refresh');
    expect(refreshDesc?.enabled).toBe(false);
    expect(refreshDesc?.inFlight).toBe(true);
    expect(refreshDesc?.disabledReason).toBe('in_flight');

    // 完成后释放锁
    resolveInFlight();
    await Promise.resolve();
    await Promise.resolve();
    expect(controller.isActionInFlight('repo.refresh')).toBe(false);

    // Windows 快捷键 Ctrl+Shift+O 触发打开仓库
    clock += 200;
    const winOpen = createKeyEvent({
      key: 'o',
      code: 'KeyO',
      ctrlKey: true,
      shiftKey: true,
    });
    const winOpenRes = await controller.handleKeyDown(winOpen.event, {
      platform: 'windows',
    });
    expect(winOpenRes?.executed).toBe(true);
    expect(winOpen.wasPrevented()).toBe(true);
    expect(openRuns).toBe(1);

    // 解绑原生菜单监听并销毁控制器后，迟到事件绝不再触发
    unbindMenu();
    expect(controller.getState().nativeMenuBound).toBe(false);
    clock += 200;
    emitLocalIpcEvent({
      eventName: 'turret:action:file/open_repo',
      repoId: null,
      stateVersion: null,
      seq: 3,
      payload: {},
    });
    await Promise.resolve();
    expect(openRuns).toBe(1);

    controller.dispose();
    expect(controller.getState().disposed).toBe(true);
    const afterDispose = await controller.triggerFromButton('file.open_repo');
    expect(afterDispose.executed).toBe(false);
    expect(afterDispose.reason).toBe('disposed');

    // 验证载荷解析辅助函数对非法载荷安全返回 null
    expect(parseNativeMenuActionPayload(TAURI_ACTION_EVENT_NAME, 'file.open_repo')).toEqual({
      actionId: 'file.open_repo',
      repoId: null,
      invocationId: null,
      windowLabel: null,
      selectionEpoch: null,
    });
    expect(
      parseNativeMenuActionPayload('turret:action:repo/refresh', {
        invocationId: 'inv-9',
      }),
    ).toEqual({
      actionId: 'repo.refresh',
      repoId: null,
      invocationId: 'inv-9',
      windowLabel: null,
      selectionEpoch: null,
    });
    expect(parseNativeMenuActionPayload(TAURI_ACTION_EVENT_NAME, { actionId: 'unknown' })).toBeNull();
  });
});

describe('10E.3 焦点作用域、文本输入优先级与忙碌状态启用/禁用规则（a14）', () => {
  it('严格遵循 focusScope、isTextInputFocused、hasRepo 与 isBusy 启用/禁用裁决', async () => {
    let currentCtx = makeContext({
      focusScope: 'composer',
      isTextInputFocused: true,
      hasRepo: true,
      isBusy: false,
    });

    const stageAllSpy = vi.fn();
    const fetchSpy = vi.fn();
    const commitSpy = vi.fn();
    const refreshSpy = vi.fn();
    const openSpy = vi.fn();

    const actions = createTestActionsStoreWithWaves(['10E.3', '10C.1', '10D.2', '11C.3', '20C.3']);
    const controller = createToolbarController({
      actions,
      deliveredWaves: 'all',
      platform: 'macos',
      dedupWindowMs: 0,
      getContext: () => currentCtx,
      onOpenRepo: openSpy,
      onRefreshRepo: refreshSpy,
    });
    controller.registerActionHandler('working_copy.stage_all', stageAllSpy);
    controller.registerActionHandler('remote.fetch', fetchSpy);
    controller.registerActionHandler('repo.commit', commitSpy);

    // 1. 文本输入框聚焦时：edit.undo (native_first) 让渡原生文本编辑，不 preventDefault
    const undoKey = createKeyEvent({ key: 'z', code: 'KeyZ', metaKey: true });
    const undoRes = await controller.handleKeyDown(undoKey.event);
    expect(undoRes?.executed).toBe(false);
    expect(undoRes?.reason).toBe('yielded_to_text_input');
    expect(undoKey.wasPrevented()).toBe(false);

    // 2. 文本输入框聚焦时：Stage All (disabled_in_text_input) 严禁触发，不 preventDefault
    const stageKey = createKeyEvent({
      key: 'e',
      code: 'KeyE',
      metaKey: true,
      shiftKey: true,
    });
    const stageRes = await controller.handleKeyDown(stageKey.event);
    expect(stageRes?.executed).toBe(false);
    expect(stageRes?.reason).toBe('disabled_in_text_input');
    expect(stageKey.wasPrevented()).toBe(false);
    expect(stageAllSpy).not.toHaveBeenCalled();

    // 3. 文本输入框聚焦时：repo.refresh 与 file.open_repo (app_handles) 允许正常触发
    const refreshKey = createKeyEvent({ key: 'r', code: 'KeyR', metaKey: true });
    const refreshRes = await controller.handleKeyDown(refreshKey.event);
    expect(refreshRes?.executed).toBe(true);
    expect(refreshKey.wasPrevented()).toBe(true);
    expect(refreshSpy).toHaveBeenCalledTimes(1);

    // 4. 焦点作用域限制：sidebar 下触发仅限 working_copy/composer 的 repo.commit 被禁用
    currentCtx = makeContext({
      focusScope: 'sidebar',
      isTextInputFocused: false,
      hasRepo: true,
      hasStagedChanges: true,
      isBusy: false,
    });
    expect(controller.evaluateAction('repo.commit')).toEqual({
      enabled: false,
      implemented: true,
      reason: 'scope_mismatch',
    });

    // 切换到 composer 后可用
    currentCtx = { ...currentCtx, focusScope: 'composer' };
    expect(controller.evaluateAction('repo.commit').enabled).toBe(true);

    // 5. 忙碌状态（isBusy: true）：所有 disabledDuringBusy 动作严格禁用，无仓时不拦截 Cmd+R
    currentCtx = makeContext({
      focusScope: 'working_copy',
      isTextInputFocused: false,
      hasRepo: true,
      hasStagedChanges: true,
      hasUnstagedChanges: true,
      hasUpstream: true,
      isBusy: true,
    });
    for (const busySensitiveId of [
      'remote.fetch',
      'remote.pull',
      'remote.push',
      'branch.new',
      'repo.stash_save',
      'working_copy.stage_all',
      'repo.commit',
    ]) {
      const check = evaluateToolbarActionEnablement(busySensitiveId, currentCtx, {
        deliveredWaves: 'all',
        hasHandler: true,
      });
      expect(check.enabled, `${busySensitiveId} must be disabled during busy`).toBe(false);
      expect(check.reason).toBe('busy');
    }

    const fetchDuringBusy = await controller.triggerFromButton('remote.fetch');
    expect(fetchDuringBusy.executed).toBe(false);
    expect(fetchDuringBusy.reason).toBe('busy');
    expect(fetchSpy).not.toHaveBeenCalled();

    // 无仓库时按 Cmd+R：禁用且绝不 preventDefault
    currentCtx = makeContext({ hasRepo: false, isBusy: false });
    const noRepoRefreshKey = createKeyEvent({ key: 'r', code: 'KeyR', metaKey: true });
    const noRepoRefreshRes = await controller.handleKeyDown(noRepoRefreshKey.event);
    expect(noRepoRefreshRes?.executed).toBe(false);
    expect(noRepoRefreshRes?.reason).toBe('no_repo');
    expect(noRepoRefreshKey.wasPrevented()).toBe(false);

    // 按键连发（repeat: true）与已拦截事件（defaultPrevented: true）直接忽略
    currentCtx = makeContext({ hasRepo: true });
    const repeatOpen = createKeyEvent({
      key: 'o',
      code: 'KeyO',
      metaKey: true,
      repeat: true,
    });
    expect(await controller.handleKeyDown(repeatOpen.event)).toBeNull();
    expect(openSpy).not.toHaveBeenCalled();

    const preventedOpen = createKeyEvent({
      key: 'o',
      code: 'KeyO',
      metaKey: true,
      defaultPrevented: true,
    });
    expect(await controller.handleKeyDown(preventedOpen.event)).toBeNull();
    expect(openSpy).not.toHaveBeenCalled();

    controller.dispose();
  });
});

describe('10E.3 Activity 实时输出流、分色渲染、耗时、取消防连点与非模态工作区联动（a01 / a09 / a14）', () => {
  it('支持 stdout/stderr/system 实时追加、IpcStreamFrame / Hook 事件消费、耗时与取消操作防连点', async () => {
    let clock = 20_000;
    let resolveCancel!: () => void;
    const cancelSpy = vi.fn(
      () =>
        new Promise<void>((resolve) => {
          resolveCancel = resolve;
        }),
    );

    const activity = createActivityController({
      now: () => clock,
      onCancelTask: cancelSpy,
    });

    expect(formatActivityDuration(0)).toBe('0ms');
    expect(formatActivityDuration(420)).toBe('420ms');
    expect(formatActivityDuration(2_350)).toBe('2.4s');
    expect(formatActivityDuration(125_000)).toBe('2m 5s');

    const task = activity.startTask({
      taskId: 'task-commit-hook',
      operationId: 'op-commit-1',
      requestId: 'req-commit-1',
      repoId: 'repo-10e3',
      title: 'Git Commit (Hooks)',
      operationType: 'commit',
      cancellable: true,
      phase: 'running pre-commit',
    });
    expect(task.status).toBe('running');

    // 实时追加 stdout、stderr 与 system 输出并消费 Hook 事件与 IpcStreamFrame
    clock += 350;
    expect(
      activity.appendOutput(task.taskId, {
        stream: 'stdout',
        text: '[pre-commit] checking TypeScript types...',
        seq: 1,
      }),
    ).toBe(true);

    // 乱序/重复 seq 严格忽略
    expect(
      activity.appendOutput(task.taskId, {
        stream: 'stdout',
        text: 'DUPLICATE_SEQ_IGNORED',
        seq: 1,
      }),
    ).toBe(false);

    clock += 450;
    expect(
      activity.ingestHookOutputEvent({
        eventName: REPO_COMMIT_HOOK_OUTPUT_EVENT,
        repoId: 'repo-10e3',
        stateVersion: null,
        seq: 2,
        payload: {
          repoId: 'repo-10e3',
          operationId: 'op-commit-1',
          seq: 2,
          line: 'error: lint failed in src/main.ts',
        },
      }),
    ).toBe(true);

    clock += 700;
    expect(
      activity.ingestStreamFrame(task.taskId, {
        kind: 'progress',
        operationId: 'op-commit-1',
        seq: 3,
        phase: 'running commit-msg',
        percent: 65,
        message: 'Validating commit subject length',
      }),
    ).toBe(true);

    const runningSnap = activity.getTask(task.taskId);
    expect(runningSnap?.durationMs).toBe(1500);
    expect(runningSnap?.phase).toBe('running commit-msg');
    expect(runningSnap?.percent).toBe(65);
    expect(runningSnap?.lines.map((l) => l.stream)).toEqual(['stdout', 'stderr', 'system']);

    // SSR 验证非模态属性、stdout/stderr/system 分色行、耗时与取消按钮
    const runningRender = render(Activity, {
      props: { controller: activity, open: true },
    });
    const panelTag = extractTagByTestId(runningRender.body, 'activity-panel');
    expect(panelTag).toContain('role="region"');
    expect(panelTag).toContain('data-non-modal="true"');
    expect(panelTag).toContain('data-modal="false"');
    expect(runningRender.body).not.toContain('aria-modal="true"');
    expect(runningRender.body).not.toContain('role="dialog"');
    expect(runningRender.body).toContain('Git Commit (Hooks)');
    expect(runningRender.body).toContain('运行中');
    expect(runningRender.body).toContain('1.5s');
    expect(runningRender.body).toContain('activity-log-line-stdout');
    expect(runningRender.body).toContain('activity-log-line-stderr');
    expect(runningRender.body).toContain('activity-log-line-system');
    expect(runningRender.body).not.toContain('DUPLICATE_SEQ_IGNORED');

    const cancelBtnTag = extractTagByTestId(runningRender.body, 'activity-cancel-button');
    expect(cancelBtnTag).not.toContain('disabled=""');

    // 点击取消操作 + 连点防重：取消回调严格仅执行 1 次
    const firstCancel = activity.requestCancel(task.taskId);
    const secondCancel = await activity.requestCancel(task.taskId);
    expect(secondCancel).toBe(false);
    expect(cancelSpy).toHaveBeenCalledTimes(1);
    expect(activity.getTask(task.taskId)?.cancelling).toBe(true);

    const cancellingRender = render(Activity, {
      props: { controller: activity, open: true },
    });
    const cancellingBtn = extractTagByTestId(
      cancellingRender.body,
      'activity-cancel-button',
    );
    expect(cancellingBtn).toContain('disabled=""');
    expect(cancellingBtn).toContain('aria-busy="true"');

    let cleanupCallsDuringCancel = 0;
    activity.bindTaskCleanup(task.taskId, () => {
      cleanupCallsDuringCancel += 1;
    });

    clock += 500;
    resolveCancel();
    expect(await firstCancel).toBe(true);

    // P0-06：取消回调返回后仅停留在 cancelling 中间态，绝不提前标记 cancelled 或解绑监听
    const stillCancellingSnap = activity.getTask(task.taskId);
    expect(stillCancellingSnap?.status).toBe('running');
    expect(stillCancellingSnap?.cancelling).toBe(true);
    expect(stillCancellingSnap?.subscriptionActive).toBe(true);
    expect(cleanupCallsDuringCancel).toBe(0);

    // 仅在底层真实返回终态并完成仓库状态重扫后，才落定 cancelled 并解绑监听器
    expect(
      activity.markCancelled(task.taskId, {
        stateVersion: 5,
      }),
    ).toBe(true);

    const cancelledSnap = activity.getTask(task.taskId);
    expect(cancelledSnap?.status).toBe('cancelled');
    expect(cancelledSnap?.cancelling).toBe(false);
    expect(cancelledSnap?.subscriptionActive).toBe(false);
    expect(cancelledSnap?.durationMs).toBe(2000);
    expect(cleanupCallsDuringCancel).toBe(1);

    // 验证 AI 任务显式 cancellable: true 且携带 requestId 时，调用冻结 IPC ai_cancel_generation 并经真实终态帧收口
    const cancelledAiRequestIds: string[] = [];
    setIpcTransportAdapter({
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        if (command === IPC_COMMANDS.AI_CANCEL_GENERATION && args) {
          cancelledAiRequestIds.push(String(args.requestId));
        }
        const widened: unknown = undefined;
        return widened as T;
      },
    });
    const aiActivity = createActivityController({ now: () => clock });
    const aiTask = aiActivity.startTask({
      taskId: 'task-ai-1',
      operationId: 'op-ai-1',
      requestId: 'req-ai-cancel-42',
      title: 'AI Commit Generation',
      operationType: 'ai_generate',
      cancellable: true,
    });
    expect(aiTask.cancellable).toBe(true);
    expect(await aiActivity.requestCancel(aiTask.taskId)).toBe(true);
    expect(cancelledAiRequestIds).toEqual(['req-ai-cancel-42']);
    expect(aiActivity.getTask(aiTask.taskId)?.status).toBe('running');
    expect(aiActivity.getTask(aiTask.taskId)?.cancelling).toBe(true);

    expect(
      aiActivity.ingestStreamFrame(aiTask.taskId, {
        kind: 'cancelled',
        requestId: 'req-ai-cancel-42',
        operationId: 'op-ai-1',
        seq: 1,
      }),
    ).toBe(true);
    expect(aiActivity.getTask(aiTask.taskId)?.status).toBe('cancelled');
    expect(aiActivity.getTask(aiTask.taskId)?.cancelling).toBe(false);

    activity.dispose();
    aiActivity.dispose();
  });

  it('操作进行中活动面板非模态不锁死工作区，用户仍可自由浏览并选择工作区文件列表（a09 / a14）', () => {
    const snapshot = makeSnapshot();
    const focus = createFocusStore();
    focus.syncFromRepoSnapshot(snapshot, { isBusy: true });
    focus.setScope('file_list', { isTextInputFocused: false });

    const activity = createActivityController();
    const runningTask = activity.startTask({
      taskId: 'task-long-hook',
      operationId: 'op-long-hook',
      title: 'Running Long Pre-Commit Hook',
      operationType: 'hook',
    });
    activity.appendOutput(runningTask.taskId, {
      stream: 'stdout',
      text: 'Executing test suite...',
    });

    // 活动面板展开且任务运行中（同时 isBusy: true）
    const activityHtml = render(Activity, {
      props: { controller: activity, open: true },
    }).body;
    expect(activityHtml).toContain('data-non-modal="true"');
    expect(activityHtml).toContain('data-running-count="1"');
    expect(activityHtml).not.toContain('aria-modal="true"');

    // 在任务运行且 isBusy=true 期间，用户在工作区文件列表仍能自由使用方向键切换与选择文件
    const rows = flattenVisibleFileItems(snapshot.files, 'flat');
    expect(rows.length).toBe(3);

    const firstRow = rows[0];
    expect(firstRow.kind).toBe('file');
    if (firstRow.kind === 'file') {
      focus.setSelectedFilePaths([firstRow.repoPath]);
    }

    const moveDown = resolveFileListKeyAction(rows, firstRow.id, { key: 'ArrowDown' }, {
      selectedPath: firstRow.kind === 'file' ? firstRow.repoPath : null,
      hasRepo: true,
      allowedActions: snapshot.allowedActions,
      isBusy: true,
    });
    expect(moveDown.type).toBe('select');
    if (moveDown.type === 'select' && moveDown.repoPath) {
      focus.setSelectedFilePaths([moveDown.repoPath]);
      expect(focus.selectedFilePaths).toEqual([moveDown.repoPath]);
      expect(moveDown.repoPath).not.toBe(
        firstRow.kind === 'file' ? firstRow.repoPath : '',
      );
    }

    const moveToEnd = resolveFileListKeyAction(
      rows,
      moveDown.type === 'select' ? moveDown.rowId : null,
      { key: 'End' },
      {
        hasRepo: true,
        allowedActions: snapshot.allowedActions,
        isBusy: true,
      },
    );
    expect(moveToEnd.type).toBe('select');
    if (moveToEnd.type === 'select' && moveToEnd.repoPath) {
      focus.setSelectedFilePaths([moveToEnd.repoPath]);
      expect(focus.selectedFilePaths).toEqual([moveToEnd.repoPath]);
    }

    // 活动面板本身仍在运行，未被中断
    expect(activity.getTask(runningTask.taskId)?.status).toBe('running');
    activity.dispose();
  });
});

describe('10E.3 终态自动解绑、迟到事件忽略、多任务并发/切换隔离与零泄漏（a01 / a09）', () => {
  it('任务进入 completed / failed / cancelled 任一终态后立即自动解绑全部监听与 Channel，迟到输出严格忽略', async () => {
    const channelCountBefore = getActiveIpcChannelCount();
    let clock = 30_000;
    const activity = createActivityController({ now: () => clock });

    const terminalModes: Array<'completed' | 'failed' | 'cancelled'> = [
      'completed',
      'failed',
      'cancelled',
    ];

    for (const [index, mode] of terminalModes.entries()) {
      const taskId = `task-terminal-${mode}`;
      const operationId = `op-terminal-${mode}`;
      const requestId = `req-terminal-${mode}`;
      const eventName = `turret:activity-test-${mode}`;

      const task = activity.startTask({
        taskId,
        operationId,
        requestId,
        title: `Task ${mode}`,
        operationType: 'git',
      });

      let cleanupCalls = 0;
      let eventHits = 0;
      let channelFrames = 0;

      activity.bindTaskCleanup(task.taskId, () => {
        cleanupCalls += 1;
      });
      await activity.subscribeTaskIpcEvent<{ text: string }>(
        task.taskId,
        eventName,
        (env) => {
          eventHits += 1;
          activity.appendOutput(task.taskId, {
            stream: 'stdout',
            text: env.payload.text,
          });
        },
      );
      const channel = await createIpcChannel<IpcStreamFrame>(
        (frame) => {
          channelFrames += 1;
          activity.ingestStreamFrame(task.taskId, frame);
        },
        { requestId, operationId },
      );
      activity.attachIpcChannel(task.taskId, channel);

      expect(activity.getActiveSubscriptionCount(task.taskId)).toBe(3);
      expect(activity.getTask(task.taskId)?.subscriptionActive).toBe(true);

      // 运行中正常接收实时事件与 Channel 帧
      emitLocalIpcEvent({
        eventName,
        repoId: 'repo-10e3',
        stateVersion: null,
        seq: 1,
        payload: { text: `live-event-${mode}` },
      });
      channel.emitLocal?.({
        kind: 'delta',
        requestId,
        operationId,
        seq: 2,
        chunk: `live-delta-${mode}`,
      });
      expect(eventHits).toBe(1);
      expect(channelFrames).toBe(1);

      clock += 250 * (index + 1);

      // 触发对应终态
      if (mode === 'completed') {
        expect(activity.completeTask(task.taskId, { message: 'done ok' })).toBe(true);
      } else if (mode === 'failed') {
        expect(
          activity.failTask(task.taskId, {
            code: 'HookFailed',
            message: 'pre-commit failed',
            retryable: false,
            details: { exitCode: 1, stderr: 'hook rejected' },
          }),
        ).toBe(true);
      } else {
        expect(activity.markCancelled(task.taskId, { message: 'cancelled by user' })).toBe(
          true,
        );
      }

      // 终态瞬间：全部监听、Channel 立即解绑，无残留订阅
      expect(cleanupCalls).toBe(1);
      expect(channel.isDisposed).toBe(true);
      expect(activity.getActiveSubscriptionCount(task.taskId)).toBe(0);
      expect(activity.getTask(task.taskId)?.subscriptionActive).toBe(false);

      const snapshotAtTerminal = activity.getTask(task.taskId);
      expect(snapshotAtTerminal?.status).toBe(mode);
      const lineCountAtTerminal = snapshotAtTerminal?.lines.length ?? 0;
      const durationAtTerminal = snapshotAtTerminal?.durationMs ?? 0;

      // 终态后到达的各种迟到事件、直接追加、迟到终态帧一律严格忽略
      clock += 1_000;
      emitLocalIpcEvent({
        eventName,
        repoId: 'repo-10e3',
        stateVersion: null,
        seq: 99,
        payload: { text: 'LATE_EVENT_MUST_BE_IGNORED' },
      });
      channel.emitLocal?.({
        kind: 'delta',
        requestId,
        operationId,
        seq: 100,
        chunk: 'LATE_CHANNEL_MUST_BE_IGNORED',
      });
      expect(
        activity.appendOutput(task.taskId, {
          stream: 'stderr',
          text: 'LATE_APPEND_MUST_BE_IGNORED',
        }),
      ).toBe(false);
      expect(
        activity.ingestStreamFrame(task.taskId, {
          kind: 'completed',
          requestId,
          operationId,
          seq: 101,
          stateVersion: 99,
        }),
      ).toBe(false);
      expect(activity.completeTask(task.taskId)).toBe(false);
      expect(activity.failTask(task.taskId, 'late error')).toBe(false);

      const afterLate = activity.getTask(task.taskId);
      expect(eventHits).toBe(1);
      expect(channelFrames).toBe(1);
      expect(afterLate?.status).toBe(mode);
      expect(afterLate?.lines.length).toBe(lineCountAtTerminal);
      expect(afterLate?.durationMs).toBe(durationAtTerminal);
      expect(
        afterLate?.lines.some((line) => line.text.includes('MUST_BE_IGNORED')),
      ).toBe(false);
    }

    expect(activity.getActiveSubscriptionCount()).toBe(0);
    expect(getActiveIpcChannelCount()).toBe(channelCountBefore);
    activity.dispose();
  });

  it('多任务并发运行与切换查看互不污染，切任务自动解绑视图级订阅，dispose 清零全部句柄', async () => {
    const activity = createActivityController();

    const taskA = activity.startTask({
      taskId: 'task-a',
      operationId: 'op-a',
      requestId: 'req-a',
      repoId: 'repo-a',
      title: 'Refresh Repo A',
      operationType: 'refresh',
    });

    let viewCleanupACalls = 0;
    activity.bindSelectionCleanup(() => {
      viewCleanupACalls += 1;
    });

    const taskB = activity.startTask({
      taskId: 'task-b',
      operationId: 'op-b',
      requestId: 'req-b',
      repoId: 'repo-b',
      title: 'Commit Repo B',
      operationType: 'commit',
    });

    // 启动并自动切到 B 时，绑定在 A 上的视图级订阅已自动解绑
    expect(viewCleanupACalls).toBe(1);
    expect(activity.getSelectedTask()?.taskId).toBe(taskB.taskId);

    let viewCleanupBCalls = 0;
    activity.bindSelectionCleanup(() => {
      viewCleanupBCalls += 1;
    });

    // 向 A 推送携带 B operationId 的帧被严格拒绝
    expect(
      activity.ingestStreamFrame(taskA.taskId, {
        kind: 'delta',
        requestId: 'req-b',
        operationId: 'op-b',
        seq: 1,
        chunk: 'CROSS_TASK_POLLUTION',
      }),
    ).toBe(false);

    // 并发各自追加输出，互不串流
    expect(
      activity.appendOutput(taskA.taskId, { stream: 'stdout', text: 'A-line-1' }),
    ).toBe(true);
    expect(
      activity.appendOutput(taskB.taskId, { stream: 'stderr', text: 'B-err-1' }),
    ).toBe(true);

    // 通过 Hook 事件路由到对应 operationId，异仓事件绝不污染
    expect(
      activity.ingestHookOutputEvent({
        eventName: REPO_COMMIT_HOOK_OUTPUT_EVENT,
        repoId: 'repo-a',
        stateVersion: null,
        seq: 1,
        payload: {
          repoId: 'repo-a',
          operationId: 'op-b',
          seq: 1,
          line: 'WRONG_REPO_FOR_B_IGNORED',
        },
      }),
    ).toBe(false);
    expect(
      activity.ingestHookOutputEvent({
        eventName: REPO_COMMIT_HOOK_OUTPUT_EVENT,
        repoId: 'repo-b',
        stateVersion: null,
        seq: 2,
        payload: {
          repoId: 'repo-b',
          operationId: 'op-b',
          seq: 2,
          line: '[pre-commit] repo-b ok',
        },
      }),
    ).toBe(true);

    // 手动切回 A 查看：解绑 B 的视图监听，同时 B 仍在后台运行
    expect(activity.selectTask(taskA.taskId)).toBe(true);
    expect(viewCleanupBCalls).toBe(1);
    expect(activity.getTask(taskB.taskId)?.status).toBe('running');

    // A 完成不影响 B 继续接收输出
    let taskACleanup = 0;
    let taskBCleanup = 0;
    activity.bindTaskCleanup(taskA.taskId, () => {
      taskACleanup += 1;
    });
    activity.bindTaskCleanup(taskB.taskId, () => {
      taskBCleanup += 1;
    });

    activity.completeTask(taskA.taskId);
    expect(taskACleanup).toBe(1);
    expect(taskBCleanup).toBe(0);
    expect(
      activity.appendOutput(taskB.taskId, { stream: 'stdout', text: 'B-still-running' }),
    ).toBe(true);

    const snapA = activity.getTask(taskA.taskId);
    const snapB = activity.getTask(taskB.taskId);
    expect(snapA?.lines.map((l) => l.text)).toEqual(['A-line-1']);
    expect(snapB?.lines.map((l) => l.text)).toEqual([
      'B-err-1',
      '[pre-commit] repo-b ok',
      'B-still-running',
    ]);

    // 销毁控制器释放全部剩余运行中任务句柄并拦截后续写入
    activity.dispose();
    expect(taskBCleanup).toBe(1);
    expect(activity.getActiveSubscriptionCount()).toBe(0);
    expect(
      activity.appendOutput(taskB.taskId, { stream: 'stdout', text: 'AFTER_DISPOSE' }),
    ).toBe(false);
  });
});

describe('10E.3 敏感凭据前端兜底脱敏与静态规范 / CSS Token 纪律红线', () => {
  it('redactActivityText 与 Activity/Toolbar 渲染彻底屏蔽 Bearer、Authorization、URL 密码、x-api-key 与常见 API Key/PAT/JWT，同时保留普通文本', async () => {
    const secretLiterals = [
      's3cr3tPass',
      'p@ss!word99',
      'ghp_urlsecret1234567890',
      'my-live-bearer-jwt-token-888',
      'dXNlcjpwYXNzMTIz',
      'YWRtaW46YWRtaW4=',
      'YWxpY2U6cGFzcw==',
      'tok=bearer:secret==',
      'raw:token=val999',
      'hdr_api_key_secret_777',
      'sk-proj-1234567890abcdef',
      'ghp_1234567890abcdefghij12',
      'github_pat_11ABCDEF1234567890',
      'glpat-1234567890abcdefgh',
      'AKIAIOSFODNN7EXAMPLE',
      'pw_json_secret_555',
      'tok_eq_secret_444',
      'eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiJ1c2VyMSJ9.SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c',
    ];

    const dirtyLines = [
      'fatal: unable to access https://alice:s3cr3tPass@github.com/org/repo.git/',
      'remote: https://bob:p@ss!word99@git.example.com/team/app.git failed',
      'fetching http://ghp_urlsecret1234567890@git.internal/repo.git',
      'Authorization: Bearer my-live-bearer-jwt-token-888',
      'Authorization: Basic YWRtaW46YWRtaW4=',
      'Authorization: Basic YWxpY2U6cGFzcw== status=401',
      'Authorization: Bearer tok=bearer:secret==; host=example.com',
      'Authorization: Token raw:token=val999',
      'Proxy-Authorization: Basic dXNlcjpwYXNzMTIz',
      'x-api-key: hdr_api_key_secret_777',
      'OpenAI key sk-proj-1234567890abcdef rejected',
      'GitHub PAT ghp_1234567890abcdefghij12 and github_pat_11ABCDEF1234567890',
      'GitLab token glpat-1234567890abcdefgh AWS key AKIAIOSFODNN7EXAMPLE',
      '{"password": "pw_json_secret_555"} token = tok_eq_secret_444',
      'jwt=eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiJ1c2VyMSJ9.SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c',
    ];

    for (const raw of dirtyLines) {
      const cleaned = redactActivityText(raw);
      for (const secret of secretLiterals) {
        expect(cleaned, `Leaked secret "${secret}" in "${cleaned}"`).not.toContain(secret);
      }
    }

    // 确认带 Base64 填充的 Authorization 脱敏不误吞后置普通字段，且非敏感诊断文本不被误脱敏
    expect(redactActivityText('Authorization: Basic YWxpY2U6cGFzcw== status=401')).toBe(
      'Authorization: [REDACTED] status=401',
    );
    expect(
      redactActivityText('Authorization: Bearer tok=bearer:secret==; host=example.com'),
    ).toBe('Authorization: [REDACTED]; host=example.com');
    expect(redactActivityText('Authorization: raw_opaque_tok status=403')).toBe(
      'Authorization: [REDACTED] status=403',
    );

    const benign =
      'tokenizer = safe; token_count = 7; commit a1b2c3d4; remote https://github.com/org/repo.git';
    expect(redactActivityText(benign)).toBe(benign);

    // 端到端验证 Activity.svelte 渲染结果中输出行、标题与错误摘要均零明文凭据
    const activity = createActivityController();
    const task = activity.startTask({
      taskId: 'task-redact',
      operationId: 'op-redact',
      title: 'Push https://alice:s3cr3tPass@github.com/org/repo.git',
      operationType: 'push',
    });
    for (const line of dirtyLines) {
      activity.appendOutput(task.taskId, { stream: 'stderr', text: line });
    }
    activity.failTask(task.taskId, {
      code: 'AuthFailed',
      message:
        'Auth failed with Bearer my-live-bearer-jwt-token-888 and sk-proj-1234567890abcdef',
      retryable: true,
      details: {
        stderr: 'x-api-key: hdr_api_key_secret_777 glpat-1234567890abcdefgh',
      },
    });

    const renderedActivity = render(Activity, {
      props: { controller: activity, open: true },
    });
    expect(renderedActivity.body).toContain('data-testid="activity-error-summary"');
    for (const secret of secretLiterals) {
      expect(renderedActivity.body).not.toContain(secret);
    }

    // 验证 Toolbar 错误条同样脱敏上游异常中的 URL 密码与 Bearer/sk- 凭据
    const toolbarCtrl = createToolbarController({
      actions: createActionsStore(),
      getContext: () => makeContext({ hasRepo: true }),
      onRefreshRepo: () => {
        throw new Error(
          'failed https://alice:s3cr3tPass@github.com/org/repo.git Bearer my-live-bearer-jwt-token-888 sk-proj-1234567890abcdef',
        );
      },
    });
    const failedOutcome = await toolbarCtrl.triggerFromButton('repo.refresh');
    expect(failedOutcome.executed).toBe(false);
    expect(failedOutcome.reason).toBe('handler_error');

    const renderedToolbar = render(Toolbar, {
      props: {
        controller: toolbarCtrl,
        snapshot: makeSnapshot(),
      },
    });
    expect(renderedToolbar.body).toContain('data-testid="toolbar-error-banner"');
    expect(renderedToolbar.body).not.toContain('s3cr3tPass');
    expect(renderedToolbar.body).not.toContain('my-live-bearer-jwt-token-888');
    expect(renderedToolbar.body).not.toContain('sk-proj-1234567890abcdef');

    activity.dispose();
    toolbarCtrl.dispose();
  });

  it('Toolbar.svelte 与 Activity.svelte 严格遵守 CSS 变量纪律与 scripts/lint.mjs 全部静态红线', () => {
    const componentPaths = [
      'src/components/toolbar/Toolbar.svelte',
      'src/components/toolbar/Activity.svelte',
    ];

    for (const relPath of componentPaths) {
      const source = fs.readFileSync(path.join(REPO_ROOT, relPath), 'utf8');

      // scripts/lint.mjs 规则检查
      expect(source).not.toMatch(/\bas\s+unknown\s+as\b/);
      expect(source).not.toMatch(/\bconsole\.(?:log|debug)\s*\(/);
      expect(source).not.toMatch(/@ts-(?:ignore|nocheck)\b/);
      expect(source).not.toContain('@tauri-apps/api');

      // CSS 样式严格使用 src/app.css 定义的 CSS 变量：无硬编码 px/em/rem 与 hex/rgb 颜色
      const styleMatch = /<style[^>]*>([\s\S]*?)<\/style>/i.exec(source);
      expect(styleMatch, `${relPath} must have a <style> block`).not.toBeNull();
      const styleBody = (styleMatch?.[1] ?? '').replace(/\/\*[\s\S]*?\*\//g, '');
      expect(styleBody).not.toMatch(/\b\d+(?:\.\d+)?(?:px|em|rem)\b/);
      expect(styleBody).not.toMatch(/#[0-9a-fA-F]{3,8}\b/);
      expect(styleBody).not.toMatch(/\brgba?\s*\(/i);

      // 非模态纪律：Activity 与 Toolbar 严禁使用全屏 fixed 遮罩
      expect(styleBody).not.toMatch(/position\s*:\s*fixed/i);
    }
  });
});

describe('10E R1 缺陷修复回归测试（P0-03 / P0-06 / P1-18 / P1-19 / P1-20 / P2-01 / P2-02）', () => {
  it('P0-06 & P2-01：任务默认不可取消、无 handler 严禁虚假取消、cancelling 仅在底层终态+重扫后收口，且优先采信显式 stream 字段', async () => {
    const activity = createActivityController();

    // 1. 默认 cancellable 为 false，无 handler 严禁取消
    const defaultHook = activity.startTask({
      taskId: 'task-default-non-cancel',
      operationId: 'op-hook-default',
      repoId: 'repo-p06',
      title: 'Pre-Commit Hook (Default)',
      operationType: 'hook',
    });
    expect(defaultHook.cancellable).toBe(false);
    expect(await activity.requestCancel(defaultHook.taskId)).toBe(false);
    expect(activity.getTask(defaultHook.taskId)?.status).toBe('running');
    expect(activity.getTask(defaultHook.taskId)?.cancelling).toBe(false);
    expect(activity.getTask(defaultHook.taskId)?.lines).toHaveLength(0);

    // 2. 即使误传 cancellable: true 但未绑定取消回调或后端取消路径，仍拒绝虚假取消且 UI 不启用取消按钮
    const noHandlerTask = activity.startTask({
      taskId: 'task-no-handler',
      operationId: 'op-hook-no-handler',
      repoId: 'repo-p06',
      title: 'Unwired Hook Task',
      operationType: 'hook',
      cancellable: true,
    });
    let noHandlerCleanupCalls = 0;
    activity.bindTaskCleanup(noHandlerTask.taskId, () => {
      noHandlerCleanupCalls += 1;
    });
    expect(noHandlerTask.cancellable).toBe(false);
    expect(activity.canCancel(noHandlerTask.taskId)).toBe(false);
    expect(await activity.requestCancel(noHandlerTask.taskId)).toBe(false);
    expect(activity.getTask(noHandlerTask.taskId)?.status).toBe('running');
    expect(activity.getTask(noHandlerTask.taskId)?.cancelling).toBe(false);
    expect(noHandlerCleanupCalls).toBe(0);

    const noHandlerHtml = render(Activity, {
      props: { controller: activity, open: true },
    }).body;
    expect(noHandlerHtml).not.toContain('data-testid="activity-cancel-button"');

    // 3. P2-01：优先采信显式 stream 字段，且无显式字段时不将 "0 failed" 误判为 stderr
    expect(
      activity.ingestHookOutputEvent({
        eventName: REPO_COMMIT_HOOK_OUTPUT_EVENT,
        repoId: 'repo-p06',
        stateVersion: null,
        seq: 1,
        payload: {
          repoId: 'repo-p06',
          operationId: 'op-hook-no-handler',
          seq: 1,
          line: 'test summary: 42 passed, 0 failed, 0 errors',
        },
      }),
    ).toBe(true);
    expect(
      activity.ingestHookOutputEvent({
        eventName: REPO_COMMIT_HOOK_OUTPUT_EVENT,
        repoId: 'repo-p06',
        stateVersion: null,
        seq: 2,
        payload: {
          repoId: 'repo-p06',
          operationId: 'op-hook-no-handler',
          seq: 2,
          line: 'fatal wording but explicitly stdout',
          stream: 'stdout',
        },
      }),
    ).toBe(true);
    expect(
      activity.ingestHookOutputEvent({
        eventName: REPO_COMMIT_HOOK_OUTPUT_EVENT,
        repoId: 'repo-p06',
        stateVersion: null,
        seq: 3,
        payload: {
          repoId: 'repo-p06',
          operationId: 'op-hook-no-handler',
          seq: 3,
          line: 'plain diagnostic explicitly on stderr',
          stream: 'stderr',
        },
      }),
    ).toBe(true);
    expect(activity.getTask(noHandlerTask.taskId)?.lines.map((l) => l.stream)).toEqual([
      'stdout',
      'stdout',
      'stderr',
    ]);

    // 4. 绑定后端 operationId 取消令牌（action_dispatch operation.cancel:<id>）：取消失败可重试，成功后先停在 cancelling，待终态重扫后再落定 cancelled 并解绑
    const dispatchedCancelCalls: Array<{ actionId: string; repoId: unknown }> = [];
    let shouldFailFirstCancel = true;
    setIpcTransportAdapter({
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        if (command === IPC_COMMANDS.ACTION_DISPATCH && args) {
          dispatchedCancelCalls.push({
            actionId: String(args.actionId),
            repoId: args.repoId,
          });
          if (shouldFailFirstCancel) {
            shouldFailFirstCancel = false;
            throw {
              code: 'IoError',
              message: 'temporary cancel rpc error with OPENAI_API_KEY=opaque_value_42',
              retryable: true,
              details: null,
            };
          }
          const ok: unknown = undefined;
          return ok as T;
        }
        throw new Error(`Unexpected IPC command: ${command}`);
      },
    });

    const backendTask = activity.startTask({
      taskId: 'task-backend-commit',
      operationId: 'op-commit-real-7',
      repoId: 'repo-p06',
      title: 'Git Commit (Backend Cancellable)',
      operationType: 'commit',
      cancellable: true,
      backendCancellable: true,
    });
    let backendCleanupCalls = 0;
    activity.bindTaskCleanup(backendTask.taskId, () => {
      backendCleanupCalls += 1;
    });
    expect(backendTask.cancellable).toBe(true);

    // 首次取消失败 -> 恢复 cancelling: false，记录脱敏 stderr，且可重试
    expect(await activity.requestCancel(backendTask.taskId)).toBe(false);
    const afterFailedCancel = activity.getTask(backendTask.taskId);
    expect(afterFailedCancel?.status).toBe('running');
    expect(afterFailedCancel?.cancelling).toBe(false);
    expect(
      afterFailedCancel?.lines.some((line) => line.text.includes('opaque_value_42')),
    ).toBe(false);
    expect(backendCleanupCalls).toBe(0);

    // 重试取消成功 -> 进入 cancelling 中间态，仍保留监听不虚假标记 cancelled
    expect(await activity.requestCancel(backendTask.taskId)).toBe(true);
    expect(dispatchedCancelCalls).toEqual([
      {
        actionId: `${BACKEND_OPERATION_CANCEL_PREFIX}op-commit-real-7`,
        repoId: 'repo-p06',
      },
      {
        actionId: `${BACKEND_OPERATION_CANCEL_PREFIX}op-commit-real-7`,
        repoId: 'repo-p06',
      },
    ]);
    expect(activity.getTask(backendTask.taskId)?.status).toBe('running');
    expect(activity.getTask(backendTask.taskId)?.cancelling).toBe(true);
    expect(activity.getTask(backendTask.taskId)?.subscriptionActive).toBe(true);
    expect(backendCleanupCalls).toBe(0);

    // 底层终态 + 仓库状态重扫完成后正式收口并解绑监听
    expect(activity.markCancelled(backendTask.taskId, { stateVersion: 12 })).toBe(true);
    const finalized = activity.getTask(backendTask.taskId);
    expect(finalized?.status).toBe('cancelled');
    expect(finalized?.cancelling).toBe(false);
    expect(finalized?.subscriptionActive).toBe(false);
    expect(backendCleanupCalls).toBe(1);

    activity.dispose();
  });

  it('P1-18：Activity 与 Toolbar 统一脱敏下划线环境变量、自定义认证头、URL 凭据与嵌套错误详情，同时保留非敏感标识符', async () => {
    const leakedSecrets = [
      'opaque_value_42',
      'opaque_gh_99',
      'opaque_aws_77',
      'opaque_auth_hdr_1',
      'opaque_api_hdr_2',
      'opaque_custom_hdr_3',
      'opaque_proxy_pw_4',
      'opaque_url_secret_5',
      'opaque_nested_secret_6',
      'sk-proj-opaque99887766',
      'ghp_opaque1234567890abcd',
    ];

    const rawDiagnostic = [
      'OPENAI_API_KEY=opaque_value_42',
      'GITHUB_TOKEN=opaque_gh_99',
      'AWS_SECRET_ACCESS_KEY=opaque_aws_77',
      'X-Auth-Token: opaque_auth_hdr_1',
      'Api-Key: opaque_api_hdr_2',
      'X-Custom-Auth: Bearer opaque_custom_hdr_3',
      'Proxy-Authorization: Basic opaque_proxy_pw_4',
      'https://alice:opaque_url_secret_5@git.example.com/org/repo.git',
      'key=sk-proj-opaque99887766 pat=ghp_opaque1234567890abcd',
    ].join(' | ');

    const redactedText = redactActivityText(rawDiagnostic);
    for (const secret of leakedSecrets) {
      expect(redactedText, `Activity text leaked "${secret}"`).not.toContain(secret);
    }
    expect(redactedText).toContain('OPENAI_API_KEY=[REDACTED]');
    expect(redactedText).toContain('GITHUB_TOKEN=[REDACTED]');
    expect(redactedText).toContain('X-Auth-Token: [REDACTED]');
    expect(redactedText).toContain('Api-Key: [REDACTED]');

    // 非敏感标识符不得被误脱敏
    const benignLine = 'tokenizer = ok; token_count = 12; primary_key = id; key_length = 32';
    expect(redactActivityText(benignLine)).toBe(benignLine);

    const nestedError: CommandError = {
      code: 'AuthFailed',
      message: rawDiagnostic,
      retryable: true,
      details: {
        env: 'OPENAI_API_KEY=opaque_value_42 GITHUB_TOKEN=opaque_gh_99',
        headers: {
          'X-Auth-Token': 'opaque_auth_hdr_1',
          'X-API-Key': 'opaque_api_hdr_2',
          'X-Custom-Secret': 'opaque_nested_secret_6',
        },
        nestedList: ['Proxy-Authorization: Basic opaque_proxy_pw_4'],
      },
    };

    const cleanedActivityErr = redactCommandError(nestedError);
    const cleanedToolbarErr = sanitizeToolbarError(nestedError);
    const serializedActivity = JSON.stringify(cleanedActivityErr);
    const serializedToolbar = JSON.stringify(cleanedToolbarErr);
    for (const secret of leakedSecrets) {
      expect(serializedActivity).not.toContain(secret);
      expect(serializedToolbar).not.toContain(secret);
    }

    // 端到端验证 Toolbar 控制器记录错误时自动对下划线环境变量和自定义认证头脱敏
    const toolbarCtrl = createToolbarController({
      actions: createActionsStore(),
      getContext: () => makeContext({ hasRepo: true }),
      onRefreshRepo: () => {
        throw nestedError;
      },
    });
    const outcome = await toolbarCtrl.triggerFromButton('repo.refresh');
    expect(outcome.executed).toBe(false);
    const renderedToolbar = render(Toolbar, {
      props: { controller: toolbarCtrl, snapshot: makeSnapshot() },
    }).body;
    for (const secret of leakedSecrets) {
      expect(renderedToolbar).not.toContain(secret);
    }
    toolbarCtrl.dispose();
  });

  it('P1-19：Toolbar 原生菜单严格校验活动窗口、目标 repoId 与切换代数，并拦截切仓后的 A 仓迟到刷新快照', async () => {
    let activeRepoId: string | null = 'repo-A';
    let repoGeneration = 1;
    let windowActive = true;
    const executedRepos: string[] = [];

    const controller = createToolbarController({
      actions: createTestActionsStoreWithWaves(['10E.3']),
      dedupWindowMs: 0,
      getActiveRepoId: () => activeRepoId,
      getRepoGeneration: () => repoGeneration,
      isWindowActive: () => windowActive,
      getContext: () => makeContext({ hasRepo: activeRepoId !== null }),
      onRefreshRepo: () => {
        executedRepos.push(activeRepoId ?? 'none');
      },
    });

    // 1. 匹配当前窗口、仓库与代数 -> 正常执行
    const okRes = await controller.handleNativeMenuEvent({
      eventName: TAURI_ACTION_EVENT_NAME,
      repoId: 'repo-A',
      stateVersion: 1,
      seq: 1,
      payload: {
        actionId: 'repo.refresh',
        repoId: 'repo-A',
        repoGeneration: 1,
        invocationId: 'inv-a-1',
      },
    });
    expect(okRes?.executed).toBe(true);
    expect(executedRepos).toEqual(['repo-A']);

    // 2. 切到 B 仓（generation 递增为 2）：A 仓迟到菜单事件因 repoId 不匹配被丢弃
    activeRepoId = 'repo-B';
    repoGeneration = 2;
    const crossRepoRes = await controller.handleNativeMenuEvent({
      eventName: TAURI_ACTION_EVENT_NAME,
      repoId: 'repo-A',
      stateVersion: 1,
      seq: 2,
      payload: {
        actionId: 'repo.refresh',
        repoId: 'repo-A',
        invocationId: 'inv-a-late',
      },
    });
    expect(crossRepoRes?.executed).toBe(false);
    expect(crossRepoRes?.reason).toBe('repo_mismatch');
    expect(executedRepos).toEqual(['repo-A']);

    // 3. 同仓 B 但携带过期代数 generation=1 -> 被丢弃
    const staleGenRes = await controller.handleNativeMenuEvent({
      eventName: TAURI_ACTION_EVENT_NAME,
      repoId: 'repo-B',
      stateVersion: 1,
      seq: 3,
      payload: {
        actionId: 'repo.refresh',
        repoId: 'repo-B',
        repoGeneration: 1,
        invocationId: 'inv-b-stale-gen',
      },
    });
    expect(staleGenRes?.executed).toBe(false);
    expect(staleGenRes?.reason).toBe('stale_generation');
    expect(executedRepos).toEqual(['repo-A']);

    // 4. 非活动窗口收到原生菜单事件 -> 被丢弃
    windowActive = false;
    const inactiveRes = await controller.handleNativeMenuEvent({
      eventName: TAURI_ACTION_EVENT_NAME,
      repoId: 'repo-B',
      stateVersion: 1,
      seq: 4,
      payload: {
        actionId: 'repo.refresh',
        repoId: 'repo-B',
        repoGeneration: 2,
        invocationId: 'inv-b-inactive',
      },
    });
    expect(inactiveRes?.executed).toBe(false);
    expect(inactiveRes?.reason).toBe('inactive_window');
    expect(executedRepos).toEqual(['repo-A']);

    // 5. 异步刷新迟到快照归属校验：A 仓刷新发起时 gen=1，返回时已切到 B 仓（gen=2）-> 严格拒绝
    const lateSnapA = makeSnapshot({ repoId: 'repo-A', stateVersion: 9 });
    expect(
      shouldAcceptAsyncRepoSnapshot({
        requestedRepoId: 'repo-A',
        currentRepoId: 'repo-B',
        capturedGeneration: 1,
        currentGeneration: 2,
        capturedStateVersion: 4,
        receivedSnapshot: lateSnapA,
      }),
    ).toBe(false);
    // 切回 A 仓后代数已变为 3，仍拒绝 gen=1 的迟到响应
    expect(
      shouldAcceptAsyncRepoSnapshot({
        requestedRepoId: 'repo-A',
        currentRepoId: 'repo-A',
        capturedGeneration: 1,
        currentGeneration: 3,
        capturedStateVersion: 4,
        receivedSnapshot: lateSnapA,
      }),
    ).toBe(false);
    // 当前仓、代数与版本均匹配时放行
    expect(
      shouldAcceptAsyncRepoSnapshot({
        requestedRepoId: 'repo-A',
        currentRepoId: 'repo-A',
        capturedGeneration: 3,
        currentGeneration: 3,
        capturedStateVersion: 4,
        receivedSnapshot: lateSnapA,
      }),
    ).toBe(true);

    controller.dispose();
  });

  it('P1-20 反例 A & P2-02：0ms 键盘 + 10ms 全局菜单 + 100ms 专属菜单仅执行一次、await 期间外部 dispatchAction 不绕过互斥、监听注册失败自动回滚', async () => {
    let clock = 0;
    let refreshRuns = 0;
    const actions = createTestActionsStoreWithWaves(['10E.3']);

    const controller = createToolbarController({
      actions,
      now: () => clock,
      dedupWindowMs: 80,
      platform: 'macos',
      getContext: () => makeContext({ hasRepo: true }),
      onRefreshRepo: () => {
        refreshRuns += 1;
      },
    });

    // 0ms：键盘触发 Cmd+R
    const cmdR = createKeyEvent({ key: 'r', code: 'KeyR', metaKey: true });
    const r0 = await controller.handleKeyDown(cmdR.event);
    expect(r0?.executed).toBe(true);
    expect(refreshRuns).toBe(1);

    // 10ms：全局菜单事件命中 80ms 时间窗被拦截，但必须同步登记 invocationId
    clock = 10;
    const r10 = await controller.handleNativeMenuEvent({
      eventName: TAURI_ACTION_EVENT_NAME,
      repoId: 'repo-10e3',
      stateVersion: 4,
      seq: 1,
      payload: { actionId: 'repo.refresh', invocationId: 'inv-triple-1' },
    });
    expect(r10?.executed).toBe(false);
    expect(r10?.deduplicated).toBe(true);
    expect(refreshRuns).toBe(1);

    // 100ms（已超 80ms 窗）：同 invocationId 的专属菜单事件必须仍被幂等拦截，绝不二次执行
    clock = 100;
    const r100 = await controller.handleNativeMenuEvent({
      eventName: 'turret:action:repo/refresh',
      repoId: 'repo-10e3',
      stateVersion: 4,
      seq: 2,
      payload: { invocationId: 'inv-triple-1' },
    });
    expect(r100?.executed).toBe(false);
    expect(r100?.deduplicated).toBe(true);
    expect(refreshRuns).toBe(1);
    controller.dispose();

    // 验证 controllerInitiatedActions 豁免收窄：异步 await 期间外部 actionsStore.dispatchAction 不得绕过互斥锁
    let asyncRuns = 0;
    let releaseAsync!: () => void;
    const asyncActions = createTestActionsStoreWithWaves(['10E.3']);
    const asyncCtrl = createToolbarController({
      actions: asyncActions,
      now: () => clock,
      dedupWindowMs: 0,
      getContext: () => makeContext({ hasRepo: true }),
      onRefreshRepo: () => {
        asyncRuns += 1;
        return new Promise<void>((resolve) => {
          releaseAsync = resolve;
        });
      },
    });

    const inFlightPromise = asyncCtrl.triggerFromButton('repo.refresh');
    expect(asyncRuns).toBe(1);
    expect(asyncCtrl.isActionInFlight('repo.refresh')).toBe(true);

    // 在途期间外部直接经 actionsStore 派发同一动作 -> 必须被 in-flight 互斥拦住，绝不执行第二次
    await asyncActions.dispatchAction('repo.refresh', makeContext({ hasRepo: true }));
    expect(asyncRuns).toBe(1);

    releaseAsync();
    const settled = await inFlightPromise;
    expect(settled.executed).toBe(true);
    expect(asyncRuns).toBe(1);
    asyncCtrl.dispose();

    // P2-02：第二个监听注册失败时立即回滚并释放已取得的第一个 unlisten，不留泄漏
    const unlisten1 = vi.fn();
    let subscribeCalls = 0;
    const failingMenuCtrl = createToolbarController({
      actions: createActionsStore(),
      subscribeEvent: async () => {
        subscribeCalls += 1;
        if (subscribeCalls === 1) {
          return unlisten1;
        }
        throw new Error('listener register failed for OPENAI_API_KEY=opaque_value_42');
      },
    });

    await expect(
      failingMenuCtrl.bindNativeMenuEvents([
        TOOLBAR_ACTION_IDS.OPEN_REPO,
        TOOLBAR_ACTION_IDS.REFRESH,
      ]),
    ).rejects.toThrow();
    expect(subscribeCalls).toBe(2);
    expect(unlisten1).toHaveBeenCalledTimes(1);
    expect(failingMenuCtrl.getState().nativeMenuBound).toBe(false);
    expect(failingMenuCtrl.getState().lastError?.message).not.toContain('opaque_value_42');
    failingMenuCtrl.dispose();
  });

  it('P1-20 反例 B：Activity 替换同 taskId 任务时立即清除旧 operationId 映射，旧操作迟到输出（seq=9）绝不污染或丢弃新任务正常输出（seq=1）', async () => {
    const activity = createActivityController();

    // 1. 同一 taskId 先后启动 op-old 与 op-new
    activity.startTask({
      taskId: 'shared-task-slot',
      operationId: 'op-old',
      repoId: 'repo-iso',
      title: 'Old Operation A',
      operationType: 'commit',
    });
    activity.startTask({
      taskId: 'shared-task-slot',
      operationId: 'op-new',
      repoId: 'repo-iso',
      title: 'New Operation B',
      operationType: 'commit',
    });

    // 旧 operationId 映射必须已清除
    expect(activity.getTaskByOperationId('op-old')).toBeNull();
    expect(activity.getTaskByOperationId('op-new')?.operationId).toBe('op-new');

    // 旧操作迟到 seq=9 被严格拒绝，不得推进新任务的 lastStreamSeq
    expect(
      activity.ingestHookOutputEvent({
        eventName: REPO_COMMIT_HOOK_OUTPUT_EVENT,
        repoId: 'repo-iso',
        stateVersion: null,
        seq: 9,
        payload: {
          repoId: 'repo-iso',
          operationId: 'op-old',
          seq: 9,
          line: 'STALE_OLD_OP_OUTPUT_SEQ_9',
        },
      }),
    ).toBe(false);

    // 新操作正常 seq=1 被顺利接受
    expect(
      activity.ingestHookOutputEvent({
        eventName: REPO_COMMIT_HOOK_OUTPUT_EVENT,
        repoId: 'repo-iso',
        stateVersion: null,
        seq: 1,
        payload: {
          repoId: 'repo-iso',
          operationId: 'op-new',
          seq: 1,
          line: 'FRESH_NEW_OP_OUTPUT_SEQ_1',
        },
      }),
    ).toBe(true);

    const newTask = activity.getTask('shared-task-slot');
    expect(newTask?.operationId).toBe('op-new');
    expect(newTask?.lines.map((l) => l.text)).toEqual(['FRESH_NEW_OP_OUTPUT_SEQ_1']);

    // 2. subscribeTaskIpcEvent 绑定后任务被同 taskId 新实例替换：旧事件回调被实例 ID + operationId 彻底隔离
    const eventName = 'turret:test-instance-isolation';
    const receivedOld: string[] = [];
    const receivedNew: string[] = [];

    activity.startTask({
      taskId: 'sub-task-slot',
      operationId: 'op-sub-1',
      repoId: 'repo-iso',
      title: 'Sub Op 1',
      operationType: 'git',
    });
    await activity.subscribeTaskIpcEvent<{ operationId: string; text: string }>(
      'sub-task-slot',
      eventName,
      (env) => {
        receivedOld.push(env.payload.text);
      },
    );

    activity.startTask({
      taskId: 'sub-task-slot',
      operationId: 'op-sub-2',
      repoId: 'repo-iso',
      title: 'Sub Op 2',
      operationType: 'git',
    });
    await activity.subscribeTaskIpcEvent<{ operationId: string; text: string }>(
      'sub-task-slot',
      eventName,
      (env) => {
        receivedNew.push(env.payload.text);
      },
    );

    emitLocalIpcEvent({
      eventName,
      repoId: 'repo-iso',
      stateVersion: null,
      seq: 1,
      payload: { operationId: 'op-sub-1', text: 'FROM_OLD_OP' },
    });
    emitLocalIpcEvent({
      eventName,
      repoId: 'repo-iso',
      stateVersion: null,
      seq: 2,
      payload: { operationId: 'op-sub-2', text: 'FROM_NEW_OP' },
    });
    // 异仓事件即使带 op-sub-2 也被隔离拒绝
    emitLocalIpcEvent({
      eventName,
      repoId: 'repo-foreign',
      stateVersion: null,
      seq: 3,
      payload: { operationId: 'op-sub-2', text: 'FROM_FOREIGN_REPO' },
    });

    expect(receivedOld).toEqual([]);
    expect(receivedNew).toEqual(['FROM_NEW_OP']);
    activity.dispose();
  });

  it('P0-03：actions.svelte.ts 生产单例开放 10E 全部已交付动作且保持 10P 契约基线兼容，App.svelte 正式接入全部 10E 组件', async () => {
    // 1. 10P 冻结基线与无参 createActionsStore() 零破坏
    expect(CURRENT_DELIVERED_WAVES.has('10P')).toBe(true);
    expect(CURRENT_DELIVERED_WAVES.has('10C.1')).toBe(false);
    const baselineStore = createActionsStore();
    const unregBaseline = baselineStore.registerHandler('file.open_repo', () => {});
    const baselineRes = await baselineStore.dispatchAction('file.open_repo', makeContext());
    unregBaseline();
    expect(baselineRes.executed).toBe(false);
    expect(baselineRes.reason).toBe('not_implemented');

    // 2. 生产波次集合与生产单例 actionsStore 开放 10E 已交付动作，未交付波次仍保持禁止
    for (const wave of ['10P', '10B.3', '10C.1', '10D.2', '10D.4', '10E.1', '10E.2', '10E.3']) {
      expect(PRODUCTION_DELIVERED_WAVES.has(wave), `Missing delivered wave ${wave}`).toBe(true);
    }
    const openAction = getActionById('file.open_repo');
    const refreshAction = getActionById('repo.refresh');
    const aiAction = getActionById('composer.ai_generate');
    const futureAction = getActionById('remote.fetch');
    expect(openAction && isActionDeliveredInProduction(openAction)).toBe(true);
    expect(refreshAction && isActionDeliveredInProduction(refreshAction)).toBe(true);
    expect(aiAction && isActionDeliveredInProduction(aiAction)).toBe(true);
    expect(futureAction && isActionDeliveredInProduction(futureAction)).toBe(false);

    const executedProdIds: string[] = [];
    const prodCleanup = [
      actionsStore.registerHandler('file.open_repo', () => {
        executedProdIds.push('file.open_repo');
      }),
      actionsStore.registerHandler('repo.refresh', () => {
        executedProdIds.push('repo.refresh');
      }),
      actionsStore.registerHandler('composer.ai_generate', () => {
        executedProdIds.push('composer.ai_generate');
      }),
      actionsStore.registerHandler('remote.fetch', () => {
        executedProdIds.push('remote.fetch');
      }),
    ];

    try {
      const ctx = makeContext({ focusScope: 'composer' });
      expect((await actionsStore.dispatchAction('file.open_repo', ctx)).executed).toBe(true);
      expect((await actionsStore.dispatchAction('repo.refresh', ctx)).executed).toBe(true);
      expect((await actionsStore.dispatchAction('composer.ai_generate', ctx)).executed).toBe(
        true,
      );
      const blockedFuture = await actionsStore.dispatchAction('remote.fetch', ctx);
      expect(blockedFuture.executed).toBe(false);
      expect(blockedFuture.reason).toBe('not_implemented');
      expect(executedProdIds).toEqual([
        'file.open_repo',
        'repo.refresh',
        'composer.ai_generate',
      ]);
    } finally {
      for (const unreg of prodCleanup) {
        unreg();
      }
    }

    // 3. 验证 src/App.svelte 正式导入并接线全部 10E 组件与事件流（包含 DiffViewer 进入生产入口）
    const appSource = fs.readFileSync(path.join(REPO_ROOT, 'src/App.svelte'), 'utf8');
    for (const requiredImport of [
      './components/toolbar/Toolbar.svelte',
      './components/toolbar/Activity.svelte',
      './components/diff-viewer/DiffViewer.svelte',
      './components/working-copy/AiControls.svelte',
      './components/working-copy/Composer.svelte',
      './components/working-copy/FileList.svelte',
      './components/working-copy/StatusBanner.svelte',
      './components/sidebar/Sidebar.svelte',
    ]) {
      expect(appSource, `App.svelte must import ${requiredImport}`).toContain(requiredImport);
    }
    expect(appSource).toContain('<Toolbar');
    expect(appSource).toContain('<Activity');
    expect(appSource).toContain('<DiffViewer');
    expect(appSource).toContain('<AiControls');
    expect(appSource).toContain('<Composer');
    expect(appSource).toContain('<FileList');
    expect(appSource).toContain('turret:repo-snapshot-updated');
  });
});
