// F2b（冲突文件外部编辑器打开）真实 App.svelte 端到端 UI 验收套件：
// 覆盖 StatusBanner 与 FileList 冲突文件外部编辑器按钮渲染、点击调用、首尾空白路径保留、
// 多冲突文件与跨入口（StatusBanner ↔ FileList）严格共享加载态防重入、
// 旧暂存错误不吞没外部编辑器错误、冲突消失自动清错以及切仓隔离保护。

import { afterEach, describe, expect, it } from 'vitest';
import {
  DEFAULT_MAIN_LAYOUT,
  IPC_COMMANDS,
  setIpcTransportAdapter,
  type AppBootstrapResponse,
  type CommandError,
  type IpcTransportAdapter,
  type LayoutSnapshot,
  type NativeWindowBridge,
  type OpenInEditorRequest,
  type OpenInEditorResult,
  type RepoSnapshot,
  type WindowKind,
} from '$lib/ipc';
import type {
  BookmarkStoreSnapshot,
  RefTreeSnapshot,
  WindowFocusRequest,
  WindowFocusResponse,
} from '$lib/ipc_m11';
import { actionsStore } from '$stores/actions.svelte';
import { draftStore } from '$stores/draft.svelte';
import { layoutStore } from '$stores/layout.svelte';
import { repoStore } from '$stores/repo.svelte';
import {
  compileClientSvelteComponent,
  createInMemorySvelteRenderer,
  flushMicrotasks,
  flushSync,
  makeSnapshot,
  mount,
  unmount,
  type TestElementNode,
} from './a-shared';

interface AppMountProps extends Record<string, unknown> {
  windowLabel?: string;
  windowBridge?: NativeWindowBridge | null;
}

function asIpcResult<T>(value: unknown): T {
  return value as T;
}

function readRequestArg<T>(args: Record<string, unknown> | undefined): T {
  const raw: unknown = args ? Reflect.get(args, 'request') : undefined;
  return raw as T;
}

function readArgString(
  args: Record<string, unknown> | undefined,
  key: string,
): string | null {
  const raw: unknown = args ? Reflect.get(args, key) : undefined;
  return typeof raw === 'string' ? raw : null;
}

function createDeferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

function makeOid(seed: number): string {
  return seed.toString(16).padStart(40, '0');
}

async function flushAsyncTicks(rounds = 12): Promise<void> {
  await flushMicrotasks(rounds);
  flushSync();
}

function sleepMs(ms: number): Promise<void> {
  return new Promise((resolve) => {
    setTimeout(resolve, ms);
  });
}

function makeMockBootstrap(): AppBootstrapResponse {
  return {
    appName: 'Turret',
    appVersion: '0.1.0-test',
    platform: 'macos',
    arch: 'aarch64',
    appDataDir: '/tmp/turret-ui-f2b-app-data',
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

function makeEmptyBookmarks(): BookmarkStoreSnapshot {
  return {
    schemaVersion: 1,
    folders: [],
    bookmarks: [],
    recents: [],
  };
}

function makeSampleRefs(repoId: string): RefTreeSnapshot {
  return {
    repoId,
    stateVersion: 2,
    headRef: 'refs/heads/main',
    headOid: makeOid(10),
    dirty: false,
    lastFetchTimestampMs: null,
    localBranches: [
      {
        fullName: 'refs/heads/main',
        shortName: 'main',
        kind: 'LocalBranch',
        targetOid: makeOid(10),
        isHead: true,
        upstreamFullName: null,
        aheadBehind: null,
        remoteName: null,
      },
    ],
    remoteBranches: [],
    tags: [],
  };
}

function tryHandleCommonIpc<T>(
  command: string,
  args?: Record<string, unknown>,
): { handled: true; value: T } | { handled: false } {
  if (command === IPC_COMMANDS.APP_BOOTSTRAP) {
    return { handled: true, value: asIpcResult<T>(makeMockBootstrap()) };
  }
  if (command === IPC_COMMANDS.LAYOUT_LOAD) {
    const reqRepoId = readArgString(args, 'repoId');
    const rawKind = readArgString(args, 'windowKind');
    const windowKind: WindowKind = rawKind === 'bookmarks' ? 'bookmarks' : 'main';
    const layout: LayoutSnapshot = {
      ...structuredClone(DEFAULT_MAIN_LAYOUT),
      repoId: reqRepoId,
      windowKind,
    };
    return { handled: true, value: asIpcResult<T>(layout) };
  }
  if (command === IPC_COMMANDS.LAYOUT_SAVE) {
    return { handled: true, value: asIpcResult<T>(undefined) };
  }
  if (command === IPC_COMMANDS.BOOKMARKS_LIST) {
    return { handled: true, value: asIpcResult<T>(makeEmptyBookmarks()) };
  }
  if (command === IPC_COMMANDS.ACTION_DISPATCH) {
    const actionId = readArgString(args, 'actionId') ?? '';
    if (actionId === 'ai.secret.status') {
      return {
        handled: true,
        value: asIpcResult<T>({
          configured: false,
          confirmedConfigVersion: 0,
          activeConfigVersion: null,
          hasBoundEndpoint: false,
          boundEndpointFingerprint: null,
          endpointBindingRequired: false,
        }),
      };
    }
    return { handled: true, value: asIpcResult<T>(null) };
  }
  return { handled: false };
}

/** 通过已挂载生产 Toolbar 打开或切换指定仓库 */
async function openRepoThroughToolbar(
  host: ReturnType<typeof createInMemorySvelteRenderer>,
  root: TestElementNode,
  repoPath: string,
): Promise<void> {
  await sleepMs(95);
  const openBtn = host.findByTestId(root, 'toolbar-btn-open-repo');
  expect(openBtn).not.toBeNull();
  host.dispatchEvent(openBtn!, 'click');
  await flushAsyncTicks(6);

  const pathInput = host.findByTestId(root, 'toolbar-open-repo-input');
  const pathForm = host.findByTestId(root, 'toolbar-open-repo-prompt');
  expect(pathInput).not.toBeNull();
  expect(pathForm).not.toBeNull();

  pathInput!.value = repoPath;
  host.dispatchEvent(pathInput!, 'input');
  await sleepMs(95);
  host.dispatchEvent(pathForm!, 'submit');
  await flushAsyncTicks(16);
}

function makeMultiConflictRepoSnapshot(
  repoId: string,
  conflictPaths: readonly string[],
  stateVersion = 2,
  extraModifiedPaths: readonly string[] = [],
): RepoSnapshot {
  return makeSnapshot({
    repoId,
    worktreePath: `/tmp/${repoId}`,
    gitDirPath: `/tmp/${repoId}/.git`,
    stateVersion,
    indexVersion: 1,
    headKind: 'Normal',
    headBranch: 'main',
    headOid: makeOid(10),
    operationKind: conflictPaths.length > 0 ? 'Merging' : 'None',
    conflictCount: conflictPaths.length,
    conflictedPaths: [...conflictPaths],
    files: [
      ...conflictPaths.map((p) => ({
        repoPath: p,
        displayPath: p,
        indexStatus: 'Conflicted' as const,
        worktreeStatus: 'Conflicted' as const,
        oldPath: null,
        isConflicted: true,
      })),
      ...extraModifiedPaths.map((p) => ({
        repoPath: p,
        displayPath: p,
        indexStatus: 'Unmodified' as const,
        worktreeStatus: 'Modified' as const,
        oldPath: null,
        isConflicted: false,
      })),
    ],
    allowedActions: {
      hasStagedChanges: false,
      canCommit: false,
      canStage: conflictPaths.length > 0 || extraModifiedPaths.length > 0,
      canUnstage: false,
      canContinueOperation: false,
      canSkipOperation: false,
      canAbortOperation: conflictPaths.length > 0,
      canCreateBranchAtHead: true,
    },
  });
}

function findEditorBtnByPath(
  host: ReturnType<typeof createInMemorySvelteRenderer>,
  root: TestElementNode,
  testId: 'status-banner-open-editor' | 'file-list-open-editor',
  targetPath: string,
): TestElementNode | null {
  const buttons = host.findAllByTestId(root, testId);
  return (
    buttons.find((btn) => btn.getAttribute('data-editor-path') === targetPath) ??
    null
  );
}

function findCheckboxByPath(
  host: ReturnType<typeof createInMemorySvelteRenderer>,
  root: TestElementNode,
  targetPath: string,
): TestElementNode | null {
  const boxes = host.findAllByTestId(root, 'file-list-checkbox');
  return (
    boxes.find((box) => box.getAttribute('data-checkbox-path') === targetPath) ??
    null
  );
}

afterEach(() => {
  if (typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window) {
    Reflect.deleteProperty(window, '__TAURI_INTERNALS__');
  }
  setIpcTransportAdapter(null);
  repoStore.reset();
  layoutStore.reset();
  draftStore.reset();
  actionsStore.setFocusState('working_copy', false);
});

describe('F2b 冲突文件外部编辑器打开 App.svelte 端到端 UI 验收', () => {
  it('多冲突文件下 StatusBanner 与 FileList 严格共享在途状态，跨入口与跨文件均不可并发重入，并保留首尾空白与重试能力', async () => {
    const repoId = 'repo-f2b-ui-multi';
    const conflictPath1 = ' src/冲突 1 .ts ';
    const conflictPath2 = 'src/冲突2.ts';
    const snap = makeMultiConflictRepoSnapshot(repoId, [
      conflictPath1,
      conflictPath2,
    ]);

    const openRequests: OpenInEditorRequest[] = [];
    const deferredQueue: Array<ReturnType<typeof createDeferred<OpenInEditorResult>>> = [];

    const transport: IpcTransportAdapter = {
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        const common = tryHandleCommonIpc<T>(command, args);
        if (common.handled) {
          return common.value;
        }
        if (command === IPC_COMMANDS.WINDOW_FOCUS_OR_OPEN_REPO) {
          const req = readRequestArg<WindowFocusRequest>(args);
          const response: WindowFocusResponse = {
            outcome: 'OpenedNew',
            windowLabel: req.preferredWindowLabel ?? 'main',
            repoId,
            canonicalWorktreePath: `/tmp/${repoId}`,
            canonicalGitDirPath: `/tmp/${repoId}/.git`,
            snapshot: structuredClone(snap),
          };
          return asIpcResult<T>(response);
        }
        if (command === IPC_COMMANDS.REPO_LIST_REFS) {
          return asIpcResult<T>(makeSampleRefs(repoId));
        }
        if (command === IPC_COMMANDS.REPO_GET_SNAPSHOT) {
          return asIpcResult<T>(structuredClone(snap));
        }
        if (command === IPC_COMMANDS.REPO_OPEN_IN_EDITOR) {
          const req = readRequestArg<OpenInEditorRequest>(args);
          openRequests.push(req);
          const deferred = createDeferred<OpenInEditorResult>();
          deferredQueue.push(deferred);
          return asIpcResult<T>(await deferred.promise);
        }
        throw new Error(`Unexpected IPC command: ${command}`);
      },
    };
    setIpcTransportAdapter(transport);

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const root = host.createHostRoot();
    let mounted: Record<string, unknown> | null = null;

    try {
      const ClientApp = await compileClientSvelteComponent<AppMountProps>(
        'src/App.svelte',
        host.renderer,
      );
      mounted = mount(ClientApp, {
        target: root,
        renderer: host.renderer,
        props: { windowLabel: 'main', windowBridge: null },
      });
      await flushAsyncTicks(12);
      await openRepoThroughToolbar(host, root, `/tmp/${repoId}`);

      // 切换到扁平视图使全部多冲突文件行均直接渲染在 FileList 中
      const flatBtn = host.findByTestId(root, 'file-list-mode-flat');
      expect(flatBtn).not.toBeNull();
      host.dispatchEvent(flatBtn!, 'click');
      await flushAsyncTicks(6);

      // 1. 从 StatusBanner 点击冲突文件 1 -> StatusBanner 与 FileList 全部入口同步禁用，冲突文件 1 同步展示「打开中...」
      const bannerBtn1 = findEditorBtnByPath(
        host,
        root,
        'status-banner-open-editor',
        conflictPath1,
      );
      const bannerBtn2 = findEditorBtnByPath(
        host,
        root,
        'status-banner-open-editor',
        conflictPath2,
      );
      const fileBtn1 = findEditorBtnByPath(
        host,
        root,
        'file-list-open-editor',
        conflictPath1,
      );
      const fileBtn2 = findEditorBtnByPath(
        host,
        root,
        'file-list-open-editor',
        conflictPath2,
      );
      expect(bannerBtn1).not.toBeNull();
      expect(bannerBtn2).not.toBeNull();
      expect(fileBtn1).not.toBeNull();
      expect(fileBtn2).not.toBeNull();

      host.dispatchEvent(bannerBtn1!, 'click');
      await flushAsyncTicks(6);
      expect(openRequests).toHaveLength(1);
      expect(openRequests[0]).toEqual({ repoId, path: conflictPath1 });

      const bannerBtn1Busy = findEditorBtnByPath(
        host,
        root,
        'status-banner-open-editor',
        conflictPath1,
      )!;
      const bannerBtn2Busy = findEditorBtnByPath(
        host,
        root,
        'status-banner-open-editor',
        conflictPath2,
      )!;
      const fileBtn1Busy = findEditorBtnByPath(
        host,
        root,
        'file-list-open-editor',
        conflictPath1,
      )!;
      const fileBtn2Busy = findEditorBtnByPath(
        host,
        root,
        'file-list-open-editor',
        conflictPath2,
      )!;

      expect(host.getTextContent(bannerBtn1Busy)).toContain('打开中...');
      expect(bannerBtn1Busy.getAttribute('aria-disabled')).toBe('true');
      expect(bannerBtn2Busy.getAttribute('aria-disabled')).toBe('true');
      expect(host.getTextContent(fileBtn1Busy)).toContain('打开中...');
      expect(fileBtn1Busy.getAttribute('aria-disabled')).toBe('true');
      expect(fileBtn2Busy.getAttribute('aria-disabled')).toBe('true');

      // 跨入口及跨冲突文件并发点击：全部必须被严格拦截（IPC 总次数仍为 1）
      host.dispatchEvent(bannerBtn1Busy, 'click');
      host.dispatchEvent(bannerBtn2Busy, 'click');
      host.dispatchEvent(fileBtn1Busy, 'click');
      host.dispatchEvent(fileBtn2Busy, 'click');
      await flushAsyncTicks(6);
      expect(openRequests).toHaveLength(1);

      // 2. 冲突删除失败：StatusBanner 清晰展示中文错误，点击重试直接复发 repo_open_in_editor 并成功清除错误
      const deletedConflictError: CommandError = {
        code: 'IoError',
        message: '文件在工作区中不存在，无法用外部编辑器打开',
        retryable: true,
        details: null,
      };
      deferredQueue[0]!.reject(deletedConflictError);
      await flushAsyncTicks(10);

      const bannerErrorMsg = host.findByTestId(root, 'status-banner-error-message');
      expect(bannerErrorMsg).not.toBeNull();
      expect(host.getTextContent(bannerErrorMsg!)).toContain(
        '文件在工作区中不存在，无法用外部编辑器打开',
      );

      const bannerRetryBtn = host.findByTestId(root, 'status-banner-error-retry');
      expect(bannerRetryBtn).not.toBeNull();
      host.dispatchEvent(bannerRetryBtn!, 'click');
      await flushAsyncTicks(6);
      expect(openRequests).toHaveLength(2);
      expect(openRequests[1]).toEqual({ repoId, path: conflictPath1 });

      deferredQueue[1]!.resolve({ repoId, path: conflictPath1, opened: true });
      await flushAsyncTicks(10);
      expect(host.findByTestId(root, 'status-banner-error')).toBeNull();

      // 3. 反向跨入口防重入：从 FileList 点击冲突文件 2 -> FileList 与 StatusBanner 均同步禁用并阻止并发重入
      const fileBtn2Ready = findEditorBtnByPath(
        host,
        root,
        'file-list-open-editor',
        conflictPath2,
      )!;
      host.dispatchEvent(fileBtn2Ready, 'click');
      await flushAsyncTicks(6);
      expect(openRequests).toHaveLength(3);
      expect(openRequests[2]).toEqual({ repoId, path: conflictPath2 });

      const fileBtn1Locked = findEditorBtnByPath(
        host,
        root,
        'file-list-open-editor',
        conflictPath1,
      )!;
      const fileBtn2Locked = findEditorBtnByPath(
        host,
        root,
        'file-list-open-editor',
        conflictPath2,
      )!;
      const bannerBtn1Locked = findEditorBtnByPath(
        host,
        root,
        'status-banner-open-editor',
        conflictPath1,
      )!;
      const bannerBtn2Locked = findEditorBtnByPath(
        host,
        root,
        'status-banner-open-editor',
        conflictPath2,
      )!;

      expect(host.getTextContent(fileBtn2Locked)).toContain('打开中...');
      expect(fileBtn1Locked.getAttribute('aria-disabled')).toBe('true');
      expect(fileBtn2Locked.getAttribute('aria-disabled')).toBe('true');
      expect(host.getTextContent(bannerBtn2Locked)).toContain('打开中...');
      expect(bannerBtn1Locked.getAttribute('aria-disabled')).toBe('true');
      expect(bannerBtn2Locked.getAttribute('aria-disabled')).toBe('true');

      // 跨入口及另一冲突文件并发点击全部被拦（IPC 总次数仍为 3）
      host.dispatchEvent(fileBtn1Locked, 'click');
      host.dispatchEvent(bannerBtn1Locked, 'click');
      host.dispatchEvent(bannerBtn2Locked, 'click');
      await flushAsyncTicks(6);
      expect(openRequests).toHaveLength(3);

      // FileList 失败后可重试与关闭
      deferredQueue[2]!.reject(deletedConflictError);
      await flushAsyncTicks(10);
      expect(
        host.getTextContent(host.findByTestId(root, 'file-list-error-message')!),
      ).toContain('文件在工作区中不存在，无法用外部编辑器打开');

      const fileDismissBtn = host.findByTestId(root, 'file-list-error-dismiss');
      expect(fileDismissBtn).not.toBeNull();
      host.dispatchEvent(fileDismissBtn!, 'click');
      await flushAsyncTicks(6);
      expect(host.findByTestId(root, 'file-list-error')).toBeNull();
    } finally {
      if (mounted) {
        unmount(mounted);
      }
      restoreGlobals();
    }
  });

  it('FileList 旧暂存错误不吞没后续外部编辑器失败与重试按钮，且冲突消除后旧编辑器错误自动清理', async () => {
    const repoId = 'repo-f2b-error-isolation';
    const conflictPath1 = 'src/conflict-1.ts';
    const conflictPath2 = 'src/conflict-2.ts';
    const normalModifiedPath = 'src/normal.ts';

    let currentSnapshot = makeMultiConflictRepoSnapshot(
      repoId,
      [conflictPath1, conflictPath2],
      2,
      [normalModifiedPath],
    );
    let stageAttempt = 0;

    const transport: IpcTransportAdapter = {
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        const common = tryHandleCommonIpc<T>(command, args);
        if (common.handled) {
          return common.value;
        }
        if (command === IPC_COMMANDS.WINDOW_FOCUS_OR_OPEN_REPO) {
          const req = readRequestArg<WindowFocusRequest>(args);
          const response: WindowFocusResponse = {
            outcome: 'OpenedNew',
            windowLabel: req.preferredWindowLabel ?? 'main',
            repoId,
            canonicalWorktreePath: `/tmp/${repoId}`,
            canonicalGitDirPath: `/tmp/${repoId}/.git`,
            snapshot: structuredClone(currentSnapshot),
          };
          return asIpcResult<T>(response);
        }
        if (command === IPC_COMMANDS.REPO_LIST_REFS) {
          return asIpcResult<T>(makeSampleRefs(repoId));
        }
        if (command === IPC_COMMANDS.REPO_GET_SNAPSHOT) {
          return asIpcResult<T>(structuredClone(currentSnapshot));
        }
        if (command === IPC_COMMANDS.REPO_STAGE_PATHS) {
          stageAttempt += 1;
          if (stageAttempt === 1) {
            const lockErr: CommandError = {
              code: 'ExternalLock',
              message: '检测到外部 index.lock 锁文件，暂存已中止',
              retryable: true,
              details: null,
            };
            throw lockErr;
          }
          currentSnapshot = {
            ...currentSnapshot,
            stateVersion: currentSnapshot.stateVersion + 1,
          };
          return asIpcResult<T>(structuredClone(currentSnapshot));
        }
        if (command === IPC_COMMANDS.REPO_OPEN_IN_EDITOR) {
          const editorErr: CommandError = {
            code: 'IoError',
            message: '文件在工作区中不存在，无法用外部编辑器打开',
            retryable: true,
            details: null,
          };
          throw editorErr;
        }
        throw new Error(`Unexpected IPC command: ${command}`);
      },
    };
    setIpcTransportAdapter(transport);

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const root = host.createHostRoot();
    let mounted: Record<string, unknown> | null = null;

    try {
      const ClientApp = await compileClientSvelteComponent<AppMountProps>(
        'src/App.svelte',
        host.renderer,
      );
      mounted = mount(ClientApp, {
        target: root,
        renderer: host.renderer,
        props: { windowLabel: 'main', windowBridge: null },
      });
      await flushAsyncTicks(12);
      await openRepoThroughToolbar(host, root, `/tmp/${repoId}`);

      const flatBtn = host.findByTestId(root, 'file-list-mode-flat');
      host.dispatchEvent(flatBtn!, 'click');
      await flushAsyncTicks(6);

      // 1. 先触发普通文件暂存失败，在 FileList 中遗留 actionState.lastActionError
      const normalCheckbox = findCheckboxByPath(host, root, normalModifiedPath);
      expect(normalCheckbox).not.toBeNull();
      host.dispatchEvent(normalCheckbox!, 'click');
      await flushAsyncTicks(12);

      const stageErrMsg = host.findByTestId(root, 'file-list-error-message');
      expect(stageErrMsg).not.toBeNull();
      expect(host.getTextContent(stageErrMsg!)).toContain('index.lock');

      // 2. 不手动关闭旧暂存错误，直接点击冲突文件 2 的「编辑器」按钮并失败：
      // 必须清理旧暂存错误、清晰呈现外部编辑器失败中文提示并展示重试按钮（绝不被旧暂存错误吞没）
      const fileEditorBtn2 = findEditorBtnByPath(
        host,
        root,
        'file-list-open-editor',
        conflictPath2,
      );
      expect(fileEditorBtn2).not.toBeNull();
      host.dispatchEvent(fileEditorBtn2!, 'click');
      await flushAsyncTicks(12);

      const editorErrMsg = host.findByTestId(root, 'file-list-error-message');
      expect(editorErrMsg).not.toBeNull();
      expect(host.getTextContent(editorErrMsg!)).toContain(
        '文件在工作区中不存在，无法用外部编辑器打开',
      );
      expect(host.findByTestId(root, 'file-list-error-retry')).not.toBeNull();

      // 3. 在存在外部编辑器错误时触发暂存操作 -> 旧外部编辑器错误必须被清理
      const normalCheckboxAgain = findCheckboxByPath(host, root, normalModifiedPath);
      host.dispatchEvent(normalCheckboxAgain!, 'click');
      await flushAsyncTicks(12);
      expect(host.findByTestId(root, 'file-list-error')).toBeNull();

      // 4. 再次触发冲突文件 2 外部编辑器失败后，同仓快照刷新发现冲突文件 2 已消除 -> 旧编辑器错误必须自动清理
      const fileEditorBtn2Again = findEditorBtnByPath(
        host,
        root,
        'file-list-open-editor',
        conflictPath2,
      );
      host.dispatchEvent(fileEditorBtn2Again!, 'click');
      await flushAsyncTicks(12);
      expect(host.findByTestId(root, 'file-list-error')).not.toBeNull();

      // 模拟同仓快照刷新（如合并中止或冲突已全部解决，stateVersion 推进且目标冲突文件消失）
      currentSnapshot = makeMultiConflictRepoSnapshot(
        repoId,
        [],
        currentSnapshot.stateVersion + 1,
        [normalModifiedPath],
      );
      const applied = repoStore.applySnapshot(structuredClone(currentSnapshot), {
        generation: repoStore.selectionGeneration,
      });
      expect(applied).toBe(true);
      await flushAsyncTicks(10);

      expect(host.findByTestId(root, 'file-list-error')).toBeNull();
    } finally {
      if (mounted) {
        unmount(mounted);
      }
      restoreGlobals();
    }
  });

  it('在途打开外部编辑器期间切换仓库，旧仓迟到错误绝不污染新仓 StatusBanner 或 FileList', async () => {
    const repoA = 'repo-f2b-switch-a';
    const repoB = 'repo-f2b-switch-b';
    const snapA = makeMultiConflictRepoSnapshot(repoA, ['conflict-a.txt'], 2);
    const snapB = makeMultiConflictRepoSnapshot(repoB, ['conflict-b.txt'], 2);

    const pendingEditorA = createDeferred<OpenInEditorResult>();

    const transport: IpcTransportAdapter = {
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        const common = tryHandleCommonIpc<T>(command, args);
        if (common.handled) {
          return common.value;
        }
        if (command === IPC_COMMANDS.WINDOW_FOCUS_OR_OPEN_REPO) {
          const req = readRequestArg<WindowFocusRequest>(args);
          const isB = req.path.includes(repoB);
          const targetSnap = isB ? snapB : snapA;
          const response: WindowFocusResponse = {
            outcome: 'OpenedNew',
            windowLabel: req.preferredWindowLabel ?? 'main',
            repoId: targetSnap.repoId,
            canonicalWorktreePath: `/tmp/${targetSnap.repoId}`,
            canonicalGitDirPath: `/tmp/${targetSnap.repoId}/.git`,
            snapshot: structuredClone(targetSnap),
          };
          return asIpcResult<T>(response);
        }
        if (command === IPC_COMMANDS.REPO_LIST_REFS) {
          const req = readRequestArg<{ repoId: string }>(args);
          return asIpcResult<T>(makeSampleRefs(req.repoId));
        }
        if (command === IPC_COMMANDS.REPO_GET_SNAPSHOT) {
          const id = readArgString(args, 'repoId');
          return asIpcResult<T>(structuredClone(id === repoB ? snapB : snapA));
        }
        if (command === IPC_COMMANDS.REPO_OPEN_IN_EDITOR) {
          return asIpcResult<T>(await pendingEditorA.promise);
        }
        throw new Error(`Unexpected IPC command: ${command}`);
      },
    };
    setIpcTransportAdapter(transport);

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const root = host.createHostRoot();
    let mounted: Record<string, unknown> | null = null;

    try {
      const ClientApp = await compileClientSvelteComponent<AppMountProps>(
        'src/App.svelte',
        host.renderer,
      );
      mounted = mount(ClientApp, {
        target: root,
        renderer: host.renderer,
        props: { windowLabel: 'main', windowBridge: null },
      });
      await flushAsyncTicks(12);
      await openRepoThroughToolbar(host, root, `/tmp/${repoA}`);

      const btnA = host.findByTestId(root, 'status-banner-open-editor');
      expect(btnA).not.toBeNull();
      host.dispatchEvent(btnA!, 'click');
      await flushAsyncTicks(6);

      // 切换至 B 仓：共享在途态自动归零，B 仓编辑器按钮立即可用
      await openRepoThroughToolbar(host, root, `/tmp/${repoB}`);
      const btnB = host.findByTestId(root, 'status-banner-open-editor');
      expect(btnB).not.toBeNull();
      expect(btnB!.getAttribute('data-editor-path')).toBe('conflict-b.txt');
      expect(btnB!.getAttribute('aria-disabled')).toBeNull();

      // 旧仓 A 迟到返回失败，绝不能污染 B 仓 StatusBanner 或 FileList
      pendingEditorA.reject({
        code: 'IoError',
        message: '旧仓 A 的外部编辑器启动失败',
        retryable: true,
        details: null,
      });
      await flushAsyncTicks(12);

      expect(host.findByTestId(root, 'status-banner-error')).toBeNull();
      expect(host.findByTestId(root, 'file-list-error')).toBeNull();
    } finally {
      if (mounted) {
        unmount(mounted);
      }
      restoreGlobals();
    }
  });
});
