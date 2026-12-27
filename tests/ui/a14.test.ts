// 10F P0-08 / P0-09 独立验收用例 a14：43 项跨平台动作表审计 + 真实挂载生产 App.svelte 的三端回调与 IPC 接线验证

import fs from 'node:fs';
import path from 'node:path';
import { afterEach, describe, expect, it } from 'vitest';

import {
  ACTION_CATALOG,
  PRODUCTION_REQUIRED_ACTION_IDS,
  TAURI_ACTION_EVENT_NAME,
  normalizeShortcut,
  type ActionDefinition,
} from '$lib/actions';
import {
  DEFAULT_MAIN_LAYOUT,
  IPC_COMMANDS,
  emitLocalIpcEvent,
  setIpcTransportAdapter,
  type AppBootstrapResponse,
  type DiffRequest,
  type DiffResponse,
  type FileChangeStatus,
  type FileStatusEntry,
  type IpcTransportAdapter,
  type LayoutSnapshot,
  type NativeWindowBridge,
  type RepoSnapshot,
  type StagePathsRequest,
  type UnstagePathsRequest,
  type WindowKind,
} from '$lib/ipc';
import {
  actionsStore,
} from '$stores/actions.svelte';
import { draftStore } from '$stores/draft.svelte';
import { layoutStore } from '$stores/layout.svelte';
import { repoStore } from '$stores/repo.svelte';
import * as AppModule from '../../src/App.svelte';
import * as ToolbarModule from '../../src/components/toolbar/Toolbar.svelte';

import {
  REPO_ROOT,
  auditProductionActionObservableBehavior,
  compileClientSvelteComponent,
  createInMemorySvelteRenderer,
  createMockKeyboardEvent,
  createObservableProductionActionHarness,
  flushMicrotasks,
  flushSync,
  makeSnapshot,
  mount,
  readModuleExport,
  unmount,
  validateActionCatalogAndBindings,
} from './a-shared';

const parseNativeMenuActionPayload = readModuleExport<
  (
    eventName: string,
    payload: unknown,
  ) => {
    actionId: string;
    repoId: string | null;
    invocationId: string | null;
    windowLabel: string | null;
    selectionEpoch: number | null;
  } | null
>(ToolbarModule, 'parseNativeMenuActionPayload');

const resolveSelectedFileTogglePaths = readModuleExport<
  (entry: FileStatusEntry) => { intent: 'stage' | 'unstage'; paths: string[] }
>(AppModule, 'resolveSelectedFileTogglePaths');

interface AppMountProps extends Record<string, unknown> {
  windowLabel?: string;
  windowBridge?: NativeWindowBridge | null;
}

interface CapturedIpcCall {
  command: string;
  args: Record<string, unknown> | undefined;
}

function asIpcResult<T>(value: unknown): T {
  return value as T;
}

async function flushAsyncTicks(rounds = 8): Promise<void> {
  await flushMicrotasks(rounds);
  flushSync();
}

function sleepMs(ms: number): Promise<void> {
  return new Promise((resolve) => {
    setTimeout(resolve, ms);
  });
}

function makeRebasingRenamedSnapshot(
  repoId: string,
  stateVersion: number,
  indexVersion: number,
): RepoSnapshot {
  return makeSnapshot({
    repoId,
    worktreePath: `/tmp/${repoId}`,
    gitDirPath: `/tmp/${repoId}/.git`,
    stateVersion,
    indexVersion,
    headKind: 'Detached',
    headBranch: null,
    headOid: '1111222233334444555566667777888899990000',
    operationKind: 'Rebasing',
    operationStep: 1,
    operationTotal: 2,
    conflictCount: 0,
    conflictedPaths: [],
    files: [
      {
        repoPath: 'src/new-name.ts',
        displayPath: 'src/new-name.ts',
        indexStatus: 'Renamed',
        worktreeStatus: 'Unmodified',
        oldPath: 'src/old-name.ts',
        isConflicted: false,
      },
    ],
    allowedActions: {
      hasStagedChanges: true,
      canCommit: true,
      canStage: true,
      canUnstage: true,
      canContinueOperation: true,
      canSkipOperation: true,
      canAbortOperation: true,
      canCreateBranchAtHead: true,
    },
  });
}

function makeMockBootstrap(): AppBootstrapResponse {
  return {
    appName: 'Turret',
    appVersion: '0.1.0-test',
    platform: 'macos',
    arch: 'aarch64',
    appDataDir: '/tmp/turret-a14-app-data',
    defaultLayout: { ...DEFAULT_MAIN_LAYOUT },
    gitAvailable: true,
    gitVersion: 'git version 2.48.0',
    diffThresholds: {
      maxDiffLines: 10_000,
      maxDiffBytes: 2_000_000,
      maxDiffLineChars: 2_000,
      diffChunkMaxLines: 500,
      diffChunkMaxBytes: 262_144,
    },
  };
}

function makeMockRenamedDiff(req: DiffRequest): DiffResponse {
  return {
    repoId: req.repoId,
    repoPath: req.repoPath,
    displayPath: req.repoPath,
    basis: req.basis,
    kind: 'RenameOnly',
    stateVersion: req.stateVersion,
    indexVersion: req.indexVersion,
    requestId: req.requestId ?? null,
    ignoreWhitespace: req.ignoreWhitespace,
    sourceFingerprint: `fp-${req.repoId}-${req.repoPath}-v${req.stateVersion}`,
    totalLines: 0,
    totalBytes: 0,
    maxLineChars: 0,
    summaryOnly: false,
    truncatedReasons: [],
    oldMode: '100644',
    newMode: '100644',
    oldPath: 'src/old-name.ts',
    newPath: 'src/new-name.ts',
    hunkCount: 0,
    chunkIndex: 0,
    totalChunks: 1,
    offsetLines: 0,
    offsetBytes: 0,
    lines: [],
    chunks: [],
    contentText: null,
    imageDiff: null,
  };
}

function readActionDispatchString(args: Record<string, unknown> | undefined): string {
  const raw = args ? Reflect.get(args, 'actionId') : null;
  return typeof raw === 'string' ? raw : '';
}

function readArgRepoId(args: Record<string, unknown> | undefined): string | null {
  const raw = args ? Reflect.get(args, 'repoId') : null;
  return typeof raw === 'string' ? raw : null;
}

function readStageRequest(
  args: Record<string, unknown> | undefined,
): StagePathsRequest | null {
  const raw = args ? Reflect.get(args, 'request') : null;
  if (raw === null || typeof raw !== 'object') {
    return null;
  }
  const repoId = Reflect.get(raw, 'repoId');
  const paths = Reflect.get(raw, 'paths');
  if (typeof repoId !== 'string' || !Array.isArray(paths)) {
    return null;
  }
  return raw as StagePathsRequest;
}

function readUnstageRequest(
  args: Record<string, unknown> | undefined,
): UnstagePathsRequest | null {
  const raw = args ? Reflect.get(args, 'request') : null;
  if (raw === null || typeof raw !== 'object') {
    return null;
  }
  const repoId = Reflect.get(raw, 'repoId');
  const paths = Reflect.get(raw, 'paths');
  if (typeof repoId !== 'string' || !Array.isArray(paths)) {
    return null;
  }
  return raw as UnstagePathsRequest;
}

function makePartiallyStagedRenamedSnapshot(
  repoId: string,
  stateVersion: number,
  indexVersion: number,
  worktreeStatus: FileChangeStatus,
): RepoSnapshot {
  return makeSnapshot({
    repoId,
    worktreePath: `/tmp/${repoId}`,
    gitDirPath: `/tmp/${repoId}/.git`,
    stateVersion,
    indexVersion,
    headKind: 'Normal',
    headBranch: 'main',
    headOid: '2222333344445555666677778888999900001111',
    operationKind: 'None',
    operationStep: null,
    operationTotal: null,
    conflictCount: 0,
    conflictedPaths: [],
    files: [
      {
        repoPath: 'src/new-name.ts',
        displayPath: 'src/new-name.ts',
        indexStatus: 'Renamed',
        worktreeStatus,
        oldPath: 'src/old-name.ts',
        isConflicted: false,
      },
    ],
    allowedActions: {
      hasStagedChanges: true,
      canCommit: true,
      canStage: true,
      canUnstage: true,
      canContinueOperation: false,
      canSkipOperation: false,
      canAbortOperation: false,
      canCreateBranchAtHead: true,
    },
  });
}

afterEach(() => {
  setIpcTransportAdapter(null);
  repoStore.reset();
  layoutStore.reset();
  draftStore.reset();
  actionsStore.setFocusState('working_copy', false);
});

describe('M1.0 UI Acceptance a14 (10F P0-08 / P0-09)', () => {
  it('a14: 43-action catalog stays conflict-free with valid Tauri eventIds and non-noop observable handlers', async () => {
    const expectedActionsRaw = JSON.parse(
      fs.readFileSync(
        path.join(REPO_ROOT, 'tests', 'fixtures', 'contracts', 'actions-expected.json'),
        'utf8',
      ),
    ) as { expectedCount: number; actions: Array<{ id: string }> };

    expect(ACTION_CATALOG.length).toBe(expectedActionsRaw.expectedCount);
    expect(ACTION_CATALOG.map((a) => a.id)).toEqual(
      expectedActionsRaw.actions.map((a) => a.id),
    );

    const harness = createObservableProductionActionHarness();
    const requiredDeliveredIds = [...PRODUCTION_REQUIRED_ACTION_IDS];

    const audit = validateActionCatalogAndBindings(
      ACTION_CATALOG,
      requiredDeliveredIds,
      new Set(harness.actions.getRegisteredActionIds()),
    );
    expect(audit.errors).toEqual([]);
    expect(audit.valid).toBe(true);

    const behaviorAudit = await auditProductionActionObservableBehavior(
      harness.actions,
      harness.shellState,
      harness.effectCounts,
      harness.fullContext,
    );
    expect(behaviorAudit.errors).toEqual([]);
    expect(behaviorAudit.valid).toBe(true);

    // 验证全量 43 项动作均能通过同源原生菜单信封解析器正确解析（含 windowLabel 与 selectionEpoch）
    for (const action of ACTION_CATALOG) {
      const fromGlobal = parseNativeMenuActionPayload(TAURI_ACTION_EVENT_NAME, {
        actionId: action.id,
        repoId: 'repo-a14',
        invocationId: `inv-${action.id}`,
        windowLabel: 'main',
        selectionEpoch: 3,
      });
      expect(fromGlobal).toEqual({
        actionId: action.id,
        repoId: 'repo-a14',
        invocationId: `inv-${action.id}`,
        windowLabel: 'main',
        selectionEpoch: 3,
      });

      const fromSpecific = parseNativeMenuActionPayload(action.eventId, {
        repoId: 'repo-a14',
        windowLabel: 'main',
        selectionEpoch: 3,
      });
      expect(fromSpecific).toEqual({
        actionId: action.id,
        repoId: 'repo-a14',
        invocationId: null,
        windowLabel: 'main',
        selectionEpoch: 3,
      });
    }

    // 故障注入自证：故意将两个动作的 macOS 快捷键设为冲突时必须被审计器捕获
    const conflictedCatalog: ActionDefinition[] = ACTION_CATALOG.map((a) =>
      a.id === 'repo.refresh' ? { ...a, macosShortcut: normalizeShortcut('Cmd+O') } : a,
    );
    const conflictAudit = validateActionCatalogAndBindings(
      conflictedCatalog,
      requiredDeliveredIds,
      new Set(harness.actions.getRegisteredActionIds()),
    );
    expect(conflictAudit.valid).toBe(false);
    expect(conflictAudit.errors.some((e) => e.includes('macOS shortcut conflict'))).toBe(true);

    harness.registration.dispose();
  });

  it('a14: mounts real production App.svelte and verifies real IPC wiring across native menu, toolbar buttons, and shortcuts (10F P0-09)', async () => {
    const repoId = 'repo-a14-mount';
    const capturedCalls: CapturedIpcCall[] = [];
    let currentStateVersion = 2;
    const currentIndexVersion = 2;

    const transport: IpcTransportAdapter = {
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        capturedCalls.push({ command, args });

        if (command === IPC_COMMANDS.APP_BOOTSTRAP) {
          return asIpcResult<T>(makeMockBootstrap());
        }
        if (command === IPC_COMMANDS.LAYOUT_LOAD) {
          const reqRepoId = readArgRepoId(args);
          const rawKind = args ? Reflect.get(args, 'windowKind') : 'main';
          const windowKind: WindowKind = rawKind === 'bookmarks' ? 'bookmarks' : 'main';
          const layout: LayoutSnapshot = { ...structuredClone(DEFAULT_MAIN_LAYOUT), repoId: reqRepoId, windowKind };
          return asIpcResult<T>(layout);
        }
        if (command === IPC_COMMANDS.LAYOUT_SAVE) {
          return asIpcResult<T>(undefined);
        }
        if (command === IPC_COMMANDS.BOOKMARKS_LIST) {
          return asIpcResult<T>({
            schemaVersion: 1,
            folders: [],
            bookmarks: [],
            recents: [],
          });
        }
        if (command === IPC_COMMANDS.REPO_OPEN) {
          return asIpcResult<T>(
            makeRebasingRenamedSnapshot(repoId, currentStateVersion, currentIndexVersion),
          );
        }
        if (command === IPC_COMMANDS.REPO_GET_SNAPSHOT) {
          currentStateVersion += 1;
          return asIpcResult<T>(
            makeRebasingRenamedSnapshot(repoId, currentStateVersion, currentIndexVersion),
          );
        }
        if (command === IPC_COMMANDS.REPO_GET_DIFF) {
          const rawReq = args ? Reflect.get(args, 'request') : null;
          const req = rawReq as DiffRequest;
          return asIpcResult<T>(makeMockRenamedDiff(req));
        }
        if (command === IPC_COMMANDS.REPO_UNSTAGE_PATHS) {
          currentStateVersion += 1;
          return asIpcResult<T>(
            makeRebasingRenamedSnapshot(repoId, currentStateVersion, currentIndexVersion),
          );
        }
        if (command === IPC_COMMANDS.REPO_STAGE_PATHS) {
          currentStateVersion += 1;
          return asIpcResult<T>(
            makeRebasingRenamedSnapshot(repoId, currentStateVersion, currentIndexVersion),
          );
        }
        if (command === IPC_COMMANDS.ACTION_DISPATCH) {
          const actionId = readActionDispatchString(args);
          if (
            actionId === 'ai.secret.status' ||
            actionId.startsWith('ai.config.sync:') ||
            actionId === 'ai.config.clear' ||
            actionId.startsWith('menu.sync:') ||
            actionId.startsWith('operation.exit:')
          ) {
            return asIpcResult<T>(undefined);
          }
          return asIpcResult<T>(undefined);
        }

        throw new Error(`Unexpected IPC command in a14 mount test: ${command}`);
      },
    };
    setIpcTransportAdapter(transport);

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const root = host.createHostRoot();
    let mountedApp: Record<string, unknown> | null = null;

    try {
      const ClientApp = await compileClientSvelteComponent<AppMountProps>(
        'src/App.svelte',
        host.renderer,
      );
      mountedApp = mount(ClientApp, {
        target: root,
        renderer: host.renderer,
        props: {
          windowLabel: 'main',
          windowBridge: null,
        },
      });
      flushSync();
      await flushAsyncTicks(12);

      // 1) 通过已挂载生产 Toolbar 打开仓库，建立 Rebasing 冲突态 + 选中重命名文件（src/old-name.ts -> src/new-name.ts）
      const openBtn = host.findByTestId(root, 'toolbar-btn-open-repo');
      expect(openBtn).not.toBeNull();
      host.dispatchEvent(openBtn!, 'click');
      await flushAsyncTicks();

      const pathInput = host.findByTestId(root, 'toolbar-open-repo-input');
      const pathForm = host.findByTestId(root, 'toolbar-open-repo-prompt');
      expect(pathInput).not.toBeNull();
      expect(pathForm).not.toBeNull();

      pathInput!.value = `/tmp/${repoId}`;
      host.dispatchEvent(pathInput!, 'input');
      // 超过 Toolbar 默认 80ms 防双触发窗口后提交打开仓库表单
      await sleepMs(95);
      host.dispatchEvent(pathForm!, 'submit');
      await flushAsyncTicks(16);

      expect(repoStore.activeRepoId).toBe(repoId);
      const currentEpoch = repoStore.selectionGeneration;
      expect(currentEpoch).toBeGreaterThanOrEqual(2);

      // 验证生产 App.svelte 自动向后端同步携带 windowLabel/repoId/selectionEpoch 的 menu.sync
      const menuSyncCalls = capturedCalls.filter(
        (c) =>
          c.command === IPC_COMMANDS.ACTION_DISPATCH &&
          readActionDispatchString(c.args).startsWith('menu.sync:'),
      );
      expect(menuSyncCalls.length).toBeGreaterThanOrEqual(1);
      const latestMenuSyncRaw = readActionDispatchString(
        menuSyncCalls[menuSyncCalls.length - 1].args,
      ).slice('menu.sync:'.length);
      const latestMenuSync = JSON.parse(latestMenuSyncRaw) as {
        windowLabel: string;
        repoId: string | null;
        selectionEpoch: number;
        items: Array<{ id: string; enabled: boolean }>;
      };
      expect(latestMenuSync.windowLabel).toBe('main');
      expect(latestMenuSync.repoId).toBe(repoId);
      expect(latestMenuSync.selectionEpoch).toBe(currentEpoch);
      expect(
        latestMenuSync.items.find((i) => i.id === 'repo.operation_continue')?.enabled,
      ).toBe(true);
      expect(
        latestMenuSync.items.find((i) => i.id === 'repo.operation_skip')?.enabled,
      ).toBe(true);

      // 2) 工具栏与 StatusBanner 真实按钮触发：验证 Continue 与 Skip 参数/路由严格区分（互换立败）
      const continueBtn = host.findByTestId(root, 'status-banner-action-continue');
      const skipBtn = host.findByTestId(root, 'status-banner-action-skip');
      const refreshBtn = host.findByTestId(root, 'toolbar-btn-refresh');
      expect(continueBtn).not.toBeNull();
      expect(skipBtn).not.toBeNull();
      expect(refreshBtn).not.toBeNull();

      const beforeContinueIdx = capturedCalls.length;
      host.dispatchEvent(continueBtn!, 'click');
      await flushAsyncTicks(12);
      const continueDispatches = capturedCalls
        .slice(beforeContinueIdx)
        .filter(
          (c) =>
            c.command === IPC_COMMANDS.ACTION_DISPATCH &&
            readActionDispatchString(c.args).startsWith('operation.exit:'),
        );
      expect(continueDispatches).toHaveLength(1);
      expect(readActionDispatchString(continueDispatches[0].args)).toMatch(
        /^operation\.exit:continue:(?:op-)?operation-continue-(?:\d+(?:-\d+)?|[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}):\d+:\d+$/,
      );
      expect(readActionDispatchString(continueDispatches[0].args)).not.toContain(':skip:');
      expect(readArgRepoId(continueDispatches[0].args)).toBe(repoId);

      const beforeSkipIdx = capturedCalls.length;
      host.dispatchEvent(skipBtn!, 'click');
      await flushAsyncTicks(12);
      const skipDispatches = capturedCalls
        .slice(beforeSkipIdx)
        .filter(
          (c) =>
            c.command === IPC_COMMANDS.ACTION_DISPATCH &&
            readActionDispatchString(c.args).startsWith('operation.exit:'),
        );
      expect(skipDispatches).toHaveLength(1);
      expect(readActionDispatchString(skipDispatches[0].args)).toMatch(
        /^operation\.exit:skip:(?:op-)?operation-skip-(?:\d+(?:-\d+)?|[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}):\d+:\d+$/,
      );
      expect(readActionDispatchString(skipDispatches[0].args)).not.toContain(':continue:');
      expect(readArgRepoId(skipDispatches[0].args)).toBe(repoId);

      // 工具栏 Refresh 按钮真实触发 repo_get_snapshot
      const beforeRefreshBtnIdx = capturedCalls.length;
      host.dispatchEvent(refreshBtn!, 'click');
      await flushAsyncTicks(12);
      const refreshBtnCalls = capturedCalls
        .slice(beforeRefreshBtnIdx)
        .filter((c) => c.command === IPC_COMMANDS.REPO_GET_SNAPSHOT);
      expect(refreshBtnCalls).toHaveLength(1);
      expect(readArgRepoId(refreshBtnCalls[0].args)).toBe(repoId);

      // 3) 原生菜单事件信封（含 windowLabel / repoId / selectionEpoch）真实触发：
      // 将焦点置于 file-list-slot（非文本输入框），确保所有列表与操作菜单动作均处于可触发焦点域
      const fileListSlot = host.findByTestId(root, 'file-list-slot');
      expect(fileListSlot).not.toBeNull();
      host.setActiveElement(fileListSlot!);
      host.dispatchWindowEvent('focusin', { target: fileListSlot! });
      await flushAsyncTicks();

      // 3a) 原生菜单 repo.operation_continue 与 repo.operation_skip 严格区分路由
      const beforeMenuContinueIdx = capturedCalls.length;
      emitLocalIpcEvent({
        eventName: TAURI_ACTION_EVENT_NAME,
        repoId,
        stateVersion: currentStateVersion,
        seq: 101,
        payload: {
          actionId: 'repo.operation_continue',
          repoId,
          invocationId: 'menu-inv-continue-1',
          windowLabel: 'main',
          selectionEpoch: currentEpoch,
        },
      });
      await flushAsyncTicks(12);
      const menuContinueCalls = capturedCalls
        .slice(beforeMenuContinueIdx)
        .filter(
          (c) =>
            c.command === IPC_COMMANDS.ACTION_DISPATCH &&
            readActionDispatchString(c.args).startsWith('operation.exit:'),
        );
      expect(menuContinueCalls).toHaveLength(1);
      expect(readActionDispatchString(menuContinueCalls[0].args)).toMatch(
        /^operation\.exit:continue:/,
      );
      expect(readArgRepoId(menuContinueCalls[0].args)).toBe(repoId);

      const beforeMenuSkipIdx = capturedCalls.length;
      emitLocalIpcEvent({
        eventName: TAURI_ACTION_EVENT_NAME,
        repoId,
        stateVersion: currentStateVersion,
        seq: 102,
        payload: {
          actionId: 'repo.operation_skip',
          repoId,
          invocationId: 'menu-inv-skip-1',
          windowLabel: 'main',
          selectionEpoch: currentEpoch,
        },
      });
      await flushAsyncTicks(12);
      const menuSkipCalls = capturedCalls
        .slice(beforeMenuSkipIdx)
        .filter(
          (c) =>
            c.command === IPC_COMMANDS.ACTION_DISPATCH &&
            readActionDispatchString(c.args).startsWith('operation.exit:'),
        );
      expect(menuSkipCalls).toHaveLength(1);
      expect(readActionDispatchString(menuSkipCalls[0].args)).toMatch(
        /^operation\.exit:skip:/,
      );
      expect(readArgRepoId(menuSkipCalls[0].args)).toBe(repoId);

      // 3b) 原生菜单选中重命名文件触发 Unstage，实际发出 repo_unstage_paths 且同时包含 [oldPath, newPath]
      const beforeMenuUnstageIdx = capturedCalls.length;
      emitLocalIpcEvent({
        eventName: TAURI_ACTION_EVENT_NAME,
        repoId,
        stateVersion: currentStateVersion,
        seq: 103,
        payload: {
          actionId: 'working_copy.toggle_stage_selected',
          repoId,
          invocationId: 'menu-inv-unstage-renamed-1',
          windowLabel: 'main',
          selectionEpoch: currentEpoch,
        },
      });
      await flushAsyncTicks(12);
      const menuUnstageCalls = capturedCalls
        .slice(beforeMenuUnstageIdx)
        .filter((c) => c.command === IPC_COMMANDS.REPO_UNSTAGE_PATHS);
      expect(menuUnstageCalls).toHaveLength(1);
      const menuUnstageReq = readUnstageRequest(menuUnstageCalls[0].args);
      expect(menuUnstageReq).not.toBeNull();
      expect(menuUnstageReq!.repoId).toBe(repoId);
      expect(menuUnstageReq!.paths).toEqual(['src/old-name.ts', 'src/new-name.ts']);
      expect(menuUnstageReq!.paths).toContain('src/old-name.ts');
      expect(menuUnstageReq!.paths).toContain('src/new-name.ts');

      // 3c) 过期 selectionEpoch / 错误 windowLabel / 错误 repoId 的菜单事件全部丢弃且零 IPC 调用
      const beforeRejectedMenuIdx = capturedCalls.length;
      emitLocalIpcEvent({
        eventName: TAURI_ACTION_EVENT_NAME,
        repoId,
        stateVersion: currentStateVersion,
        seq: 104,
        payload: {
          actionId: 'repo.operation_continue',
          repoId,
          invocationId: 'menu-inv-stale-epoch',
          windowLabel: 'main',
          selectionEpoch: currentEpoch - 1,
        },
      });
      emitLocalIpcEvent({
        eventName: TAURI_ACTION_EVENT_NAME,
        repoId,
        stateVersion: currentStateVersion,
        seq: 105,
        payload: {
          actionId: 'repo.operation_skip',
          repoId,
          invocationId: 'menu-inv-wrong-window',
          windowLabel: 'secondary-window',
          selectionEpoch: currentEpoch,
        },
      });
      emitLocalIpcEvent({
        eventName: TAURI_ACTION_EVENT_NAME,
        repoId: 'repo-other',
        stateVersion: currentStateVersion,
        seq: 106,
        payload: {
          actionId: 'working_copy.toggle_stage_selected',
          repoId: 'repo-other',
          invocationId: 'menu-inv-wrong-repo',
          windowLabel: 'main',
          selectionEpoch: currentEpoch,
        },
      });
      await flushAsyncTicks(12);
      expect(capturedCalls.slice(beforeRejectedMenuIdx)).toHaveLength(0);

      // 3d) 文本输入框聚焦时原生菜单 disabled_in_text_input 动作被拦截且零 IPC 调用（10F P0-07）
      const subjectInput = host.findByTestId(root, 'composer-subject-input');
      expect(subjectInput).not.toBeNull();
      host.setActiveElement(subjectInput!);
      host.dispatchWindowEvent('focusin', { target: subjectInput! });
      await flushAsyncTicks(6);

      const beforeTextInputMenuIdx = capturedCalls.length;
      emitLocalIpcEvent({
        eventName: TAURI_ACTION_EVENT_NAME,
        repoId,
        stateVersion: currentStateVersion,
        seq: 107,
        payload: {
          actionId: 'working_copy.toggle_stage_selected',
          repoId,
          invocationId: 'menu-inv-blocked-in-input',
          windowLabel: 'main',
          selectionEpoch: currentEpoch,
        },
      });
      await flushAsyncTicks(10);
      expect(
        capturedCalls
          .slice(beforeTextInputMenuIdx)
          .filter(
            (c) =>
              c.command === IPC_COMMANDS.REPO_UNSTAGE_PATHS ||
              c.command === IPC_COMMANDS.REPO_STAGE_PATHS,
          ),
      ).toHaveLength(0);

      // 4) 真实快捷键触发（Space 取消暂存重命名文件 + Cmd+R 刷新仓库）
      host.setActiveElement(fileListSlot!);
      host.dispatchWindowEvent('focusin', { target: fileListSlot! });
      await sleepMs(95);
      await flushAsyncTicks(6);

      const beforeSpaceKeyIdx = capturedCalls.length;
      const spaceEvt = createMockKeyboardEvent({
        key: ' ',
        code: 'Space',
      });
      host.dispatchWindowEvent('keydown', spaceEvt);
      await flushAsyncTicks(12);

      const shortcutUnstageCalls = capturedCalls
        .slice(beforeSpaceKeyIdx)
        .filter((c) => c.command === IPC_COMMANDS.REPO_UNSTAGE_PATHS);
      expect(shortcutUnstageCalls).toHaveLength(1);
      const shortcutUnstageReq = readUnstageRequest(shortcutUnstageCalls[0].args);
      expect(shortcutUnstageReq).not.toBeNull();
      expect(shortcutUnstageReq!.repoId).toBe(repoId);
      expect(shortcutUnstageReq!.paths).toEqual(['src/old-name.ts', 'src/new-name.ts']);

      // 快捷键 Cmd+R 触发 repo_get_snapshot
      await sleepMs(95);
      const beforeCmdRIdx = capturedCalls.length;
      const cmdREvt = createMockKeyboardEvent({
        key: 'r',
        code: 'KeyR',
        metaKey: true,
      });
      host.dispatchWindowEvent('keydown', cmdREvt);
      await flushAsyncTicks(12);

      const shortcutRefreshCalls = capturedCalls
        .slice(beforeCmdRIdx)
        .filter((c) => c.command === IPC_COMMANDS.REPO_GET_SNAPSHOT);
      expect(shortcutRefreshCalls).toHaveLength(1);
      expect(readArgRepoId(shortcutRefreshCalls[0].args)).toBe(repoId);
    } finally {
      if (mountedApp !== null) {
        await unmount(mountedApp);
      }
      restoreGlobals();
    }
  });

  it('a14: partially-staged rename (staged old -> new + worktree modification on new) stages only [new] and never [old] via toggle_stage_selected (10I R2 P0-12)', async () => {
    // 1) 直接核对生产辅助函数 resolveSelectedFileTogglePaths：半选重命名仅暂存 [new]，全选重命名才成对取消暂存 [old, new]
    const halfStagedRenamed: FileStatusEntry = {
      repoPath: 'src/new-name.ts',
      displayPath: 'src/new-name.ts',
      indexStatus: 'Renamed',
      worktreeStatus: 'Modified',
      oldPath: 'src/old-name.ts',
      isConflicted: false,
    };
    const halfToggle = resolveSelectedFileTogglePaths(halfStagedRenamed);
    expect(halfToggle).toEqual({
      intent: 'stage',
      paths: ['src/new-name.ts'],
    });
    expect(halfToggle.paths).not.toContain('src/old-name.ts');

    const fullStagedRenamed: FileStatusEntry = {
      ...halfStagedRenamed,
      worktreeStatus: 'Unmodified',
    };
    const fullToggle = resolveSelectedFileTogglePaths(fullStagedRenamed);
    expect(fullToggle).toEqual({
      intent: 'unstage',
      paths: ['src/old-name.ts', 'src/new-name.ts'],
    });

    // 2) 真实挂载生产 App.svelte：验证原生菜单与 Space 快捷键对半选重命名均仅调用 repo_stage_paths(["src/new-name.ts"])，绝不传入 src/old-name.ts
    const repoId = 'repo-a14-half-rename';
    const capturedCalls: CapturedIpcCall[] = [];
    let currentStateVersion = 2;
    const currentIndexVersion = 2;
    let stageCallCount = 0;
    let currentWorktreeStatus: FileChangeStatus = 'Modified';

    const transport: IpcTransportAdapter = {
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        capturedCalls.push({ command, args });

        if (command === IPC_COMMANDS.APP_BOOTSTRAP) {
          return asIpcResult<T>(makeMockBootstrap());
        }
        if (command === IPC_COMMANDS.LAYOUT_LOAD) {
          const reqRepoId = readArgRepoId(args);
          const rawKind = args ? Reflect.get(args, 'windowKind') : 'main';
          const windowKind: WindowKind = rawKind === 'bookmarks' ? 'bookmarks' : 'main';
          const layout: LayoutSnapshot = {
            ...structuredClone(DEFAULT_MAIN_LAYOUT),
            repoId: reqRepoId,
            windowKind,
          };
          return asIpcResult<T>(layout);
        }
        if (command === IPC_COMMANDS.LAYOUT_SAVE) {
          return asIpcResult<T>(undefined);
        }
        if (command === IPC_COMMANDS.BOOKMARKS_LIST) {
          return asIpcResult<T>({
            schemaVersion: 1,
            folders: [],
            bookmarks: [],
            recents: [],
          });
        }
        if (command === IPC_COMMANDS.REPO_OPEN) {
          return asIpcResult<T>(
            makePartiallyStagedRenamedSnapshot(
              repoId,
              currentStateVersion,
              currentIndexVersion,
              currentWorktreeStatus,
            ),
          );
        }
        if (command === IPC_COMMANDS.REPO_GET_SNAPSHOT) {
          currentStateVersion += 1;
          return asIpcResult<T>(
            makePartiallyStagedRenamedSnapshot(
              repoId,
              currentStateVersion,
              currentIndexVersion,
              currentWorktreeStatus,
            ),
          );
        }
        if (command === IPC_COMMANDS.REPO_GET_DIFF) {
          const rawReq = args ? Reflect.get(args, 'request') : null;
          const req = rawReq as DiffRequest;
          return asIpcResult<T>(makeMockRenamedDiff(req));
        }
        if (command === IPC_COMMANDS.REPO_STAGE_PATHS) {
          stageCallCount += 1;
          currentStateVersion += 1;
          // 第 1 次暂存保持半选态供 Space 快捷键二次验证；第 2 次暂存后转为全选态供取消暂存对照验证
          if (stageCallCount >= 2) {
            currentWorktreeStatus = 'Unmodified';
          }
          return asIpcResult<T>(
            makePartiallyStagedRenamedSnapshot(
              repoId,
              currentStateVersion,
              currentIndexVersion,
              currentWorktreeStatus,
            ),
          );
        }
        if (command === IPC_COMMANDS.REPO_UNSTAGE_PATHS) {
          currentStateVersion += 1;
          return asIpcResult<T>(
            makePartiallyStagedRenamedSnapshot(
              repoId,
              currentStateVersion,
              currentIndexVersion,
              'Unmodified',
            ),
          );
        }
        if (command === IPC_COMMANDS.ACTION_DISPATCH) {
          return asIpcResult<T>(undefined);
        }
        if (command === IPC_COMMANDS.BOOKMARKS_LIST) {
          return asIpcResult<T>({
            schemaVersion: 1,
            folders: [],
            bookmarks: [],
            recents: [],
          });
        }

        throw new Error(`Unexpected IPC command in a14 P0-12 test: ${command}`);
      },
    };
    setIpcTransportAdapter(transport);

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const root = host.createHostRoot();
    let mountedApp: Record<string, unknown> | null = null;

    try {
      const ClientApp = await compileClientSvelteComponent<AppMountProps>(
        'src/App.svelte',
        host.renderer,
      );
      mountedApp = mount(ClientApp, {
        target: root,
        renderer: host.renderer,
        props: {
          windowLabel: 'main',
          windowBridge: null,
        },
      });
      flushSync();
      await flushAsyncTicks(12);

      // 打开包含半选重命名文件的仓库
      const openBtn = host.findByTestId(root, 'toolbar-btn-open-repo');
      expect(openBtn).not.toBeNull();
      host.dispatchEvent(openBtn!, 'click');
      await flushAsyncTicks();

      const pathInput = host.findByTestId(root, 'toolbar-open-repo-input');
      const pathForm = host.findByTestId(root, 'toolbar-open-repo-prompt');
      expect(pathInput).not.toBeNull();
      expect(pathForm).not.toBeNull();

      pathInput!.value = `/tmp/${repoId}`;
      host.dispatchEvent(pathInput!, 'input');
      await sleepMs(95);
      host.dispatchEvent(pathForm!, 'submit');
      await flushAsyncTicks(16);

      expect(repoStore.activeRepoId).toBe(repoId);
      const currentEpoch = repoStore.selectionGeneration;
      const fileListSlot = host.findByTestId(root, 'file-list-slot');
      expect(fileListSlot).not.toBeNull();
      host.setActiveElement(fileListSlot!);
      host.dispatchWindowEvent('focusin', { target: fileListSlot! });
      await flushAsyncTicks();

      // 2a) 原生菜单触发 working_copy.toggle_stage_selected -> 仅暂存 ['src/new-name.ts']，绝不暂存 src/old-name.ts
      const beforeMenuStageIdx = capturedCalls.length;
      emitLocalIpcEvent({
        eventName: TAURI_ACTION_EVENT_NAME,
        repoId,
        stateVersion: currentStateVersion,
        seq: 201,
        payload: {
          actionId: 'working_copy.toggle_stage_selected',
          repoId,
          invocationId: 'menu-inv-stage-half-renamed-1',
          windowLabel: 'main',
          selectionEpoch: currentEpoch,
        },
      });
      await flushAsyncTicks(12);

      const menuStageCalls = capturedCalls
        .slice(beforeMenuStageIdx)
        .filter((c) => c.command === IPC_COMMANDS.REPO_STAGE_PATHS);
      const menuUnstageCalls = capturedCalls
        .slice(beforeMenuStageIdx)
        .filter((c) => c.command === IPC_COMMANDS.REPO_UNSTAGE_PATHS);
      expect(menuUnstageCalls).toHaveLength(0);
      expect(menuStageCalls).toHaveLength(1);
      const menuStageReq = readStageRequest(menuStageCalls[0].args);
      expect(menuStageReq).not.toBeNull();
      expect(menuStageReq!.repoId).toBe(repoId);
      expect(menuStageReq!.paths).toEqual(['src/new-name.ts']);
      expect(menuStageReq!.paths).not.toContain('src/old-name.ts');

      // 2b) 键盘 Space 快捷键对半选重命名触发 -> 同样仅暂存 ['src/new-name.ts']，绝不传入 src/old-name.ts
      await sleepMs(95);
      const beforeSpaceStageIdx = capturedCalls.length;
      host.dispatchWindowEvent(
        'keydown',
        createMockKeyboardEvent({ key: ' ', code: 'Space' }),
      );
      await flushAsyncTicks(12);

      const spaceStageCalls = capturedCalls
        .slice(beforeSpaceStageIdx)
        .filter((c) => c.command === IPC_COMMANDS.REPO_STAGE_PATHS);
      const spaceUnstageCalls = capturedCalls
        .slice(beforeSpaceStageIdx)
        .filter((c) => c.command === IPC_COMMANDS.REPO_UNSTAGE_PATHS);
      expect(spaceUnstageCalls).toHaveLength(0);
      expect(spaceStageCalls).toHaveLength(1);
      const spaceStageReq = readStageRequest(spaceStageCalls[0].args);
      expect(spaceStageReq).not.toBeNull();
      expect(spaceStageReq!.paths).toEqual(['src/new-name.ts']);
      expect(spaceStageReq!.paths).not.toContain('src/old-name.ts');

      // 2c) 转为全选重命名（worktreeStatus='Unmodified'）后再按 Space -> 此时执行取消暂存并成对传入 [old, new]
      await sleepMs(95);
      const beforeFullUnstageIdx = capturedCalls.length;
      host.dispatchWindowEvent(
        'keydown',
        createMockKeyboardEvent({ key: ' ', code: 'Space' }),
      );
      await flushAsyncTicks(12);

      const fullUnstageCalls = capturedCalls
        .slice(beforeFullUnstageIdx)
        .filter((c) => c.command === IPC_COMMANDS.REPO_UNSTAGE_PATHS);
      const fullStageCalls = capturedCalls
        .slice(beforeFullUnstageIdx)
        .filter((c) => c.command === IPC_COMMANDS.REPO_STAGE_PATHS);
      expect(fullStageCalls).toHaveLength(0);
      expect(fullUnstageCalls).toHaveLength(1);
      const fullUnstageReq = readUnstageRequest(fullUnstageCalls[0].args);
      expect(fullUnstageReq).not.toBeNull();
      expect(fullUnstageReq!.paths).toEqual(['src/old-name.ts', 'src/new-name.ts']);
    } finally {
      if (mountedApp !== null) {
        await unmount(mountedApp);
      }
      restoreGlobals();
    }
  });
});
