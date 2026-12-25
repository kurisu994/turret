// F2b（冲突文件外部编辑器打开）前端单元测试：
// 覆盖 repoOpenInEditor 契约封装（严禁裁剪首尾空白）、shell-slot-bindings 接线与切仓保护、
// StatusBanner open_editor 重试优先级以及 FileList 编辑器调度器防重入与代际隔离。

import { afterEach, describe, expect, it, vi } from 'vitest';
import {
  IPC_COMMANDS,
  isCommandError,
  repoOpenInEditor,
  setIpcTransportAdapter,
  type CommandError,
  type OpenInEditorRequest,
  type OpenInEditorResult,
  type RepoSnapshot,
} from '$lib/ipc';
import { repoStore } from '$stores/repo.svelte';
import { createFocusStore } from '$stores/focus.svelte';
import { actionsStore } from '$stores/actions.svelte';
import { createActivityController } from '../../src/components/toolbar/Activity.controller';
import { createStatusBannerActionCoordinator } from '../../src/components/working-copy/statusBannerActions';
import { buildOperationContextFromSnapshot } from '../../src/components/working-copy/statusBannerModel';
import {
  createConflictEditorLauncher,
  type ConflictEditorLaunchState,
} from '../../src/components/working-copy/fileListSession';
import { createShellRuntimeWiring } from '../../src/app/shell-runtime-wiring';
import { makeSnapshot } from '../ui/a-shared';

function createDeferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

function makeConflictSnapshot(
  repoId: string,
  conflictPaths: string[],
  overrides: Partial<RepoSnapshot> = {},
): RepoSnapshot {
  return makeSnapshot({
    repoId,
    worktreePath: `/tmp/${repoId}`,
    gitDirPath: `/tmp/${repoId}/.git`,
    stateVersion: 2,
    indexVersion: 1,
    operationKind: 'Merging',
    conflictCount: conflictPaths.length,
    conflictedPaths: conflictPaths,
    files: conflictPaths.map((p) => ({
      repoPath: p,
      displayPath: p,
      indexStatus: 'Conflicted',
      worktreeStatus: 'Conflicted',
      oldPath: null,
      isConflicted: true,
    })),
    allowedActions: {
      hasStagedChanges: false,
      canCommit: false,
      canStage: true,
      canUnstage: false,
      canContinueOperation: false,
      canSkipOperation: false,
      canAbortOperation: true,
      canCreateBranchAtHead: true,
    },
    ...overrides,
  });
}

afterEach(() => {
  setIpcTransportAdapter(null);
  repoStore.reset();
  actionsStore.setFocusState('working_copy', false);
});

describe('F2b repoOpenInEditor 契约封装与首尾空白保留', () => {
  it('原样透传带首尾空白与中文字符的相对路径，绝不执行 .trim()', async () => {
    const capturedCalls: Array<{ command: string; args?: Record<string, unknown> }> = [];

    setIpcTransportAdapter({
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        capturedCalls.push({ command, args });
        const req = (args ? Reflect.get(args, 'request') : undefined) as OpenInEditorRequest;
        const result: OpenInEditorResult = {
          repoId: req.repoId,
          path: req.path,
          opened: true,
        };
        return result as T;
      },
    });

    for (const rawPath of [
      '  src/冲突 目录/file with space.txt  ',
      'gitraw:20',
      'gitraw:lit:gitraw:conflict.txt',
      'doc\\\\conflict.md',
      'foo\\',
    ]) {
      const response = await repoOpenInEditor({
        repoId: 'repo-space',
        path: rawPath,
      });
      expect(response).toEqual({
        repoId: 'repo-space',
        path: rawPath,
        opened: true,
      });
    }
    expect(capturedCalls).toHaveLength(5);
    expect(capturedCalls[0]?.command).toBe(IPC_COMMANDS.REPO_OPEN_IN_EDITOR);
    expect(capturedCalls[0]?.args).toEqual({
      request: {
        repoId: 'repo-space',
        path: '  src/冲突 目录/file with space.txt  ',
      },
    });
  });

  it('前置拒绝非法路径与越权路径，且绝不触发底层 IPC 调用', async () => {
    const invokeSpy = vi.fn();
    setIpcTransportAdapter({
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        invokeSpy(command, args);
        const dummy: unknown = { repoId: 'repo-1', path: 'a.txt', opened: true };
        return dummy as T;
      },
    });

    for (const badPath of [
      '',
      'a\0b.txt',
      'a\nb.txt',
      '/abs/path.txt',
      'C:\\Windows\\win.ini',
      '\\\\server\\share\\file.txt',
      '../outside.txt',
      'sub\\..\\outside.txt',
      '.git/config',
      'nested/.GIT/HEAD',
      'nested/GIT~1/config',
      'gitraw:',
      'gitraw:lit:',
      'gitraw:zz',
      'gitraw:2e2e2f736563726574',
      'gitraw:2e6769742f636f6e666967',
      'gitraw:610062',
    ]) {
      let caught: unknown = null;
      try {
        await repoOpenInEditor({ repoId: 'repo-1', path: badPath });
      } catch (err) {
        caught = err;
      }
      expect(isCommandError(caught)).toBe(true);
      if (isCommandError(caught)) {
        expect(caught.code).toBe('InvalidInput');
      }
    }
    expect(invokeSpy).not.toHaveBeenCalled();
  });

  it('拒绝畸形或路径被静默篡改的后端响应', async () => {
    setIpcTransportAdapter({
      async invoke<T>(): Promise<T> {
        const tampered: unknown = {
          repoId: 'repo-1',
          path: 'trimmed.txt',
          opened: true,
        };
        return tampered as T;
      },
    });

    let caught: unknown = null;
    try {
      await repoOpenInEditor({ repoId: 'repo-1', path: ' trimmed.txt ' });
    } catch (err) {
      caught = err;
    }
    expect(isCommandError(caught)).toBe(true);
    if (isCommandError(caught)) {
      expect(caught.code).toBe('SerializationError');
    }
  });
});

describe('F2b shell-slot-bindings 外部编辑器接线与切仓/关仓保护', () => {
  function createTestShellWiring() {
    const activityController = createActivityController();
    const wiring = createShellRuntimeWiring({
      getWindowLabelProp: () => 'main',
      getWindowBridgeProp: () => null,
      getResolvePreviewProp: () => undefined,
      getReleasePreviewProp: () => undefined,
      defaultResolvePreview: async () => null,
      defaultReleasePreview: async () => {},
      activityController,
      invokeRefreshRepoSnapshot: async (repoId) =>
        makeConflictSnapshot(repoId, ['src/conflict.ts']),
      sanitizeToolbarError: (err) => err,
      invokeCancelBackendOperation: async () => {},
      redactActivityText: (text) => text,
      deriveDefaultBookmarkName: (p) => p,
      getStageablePaths: () => [],
      getUnstageablePaths: () => [],
      isStagedStatus: () => false,
      isUnstagedStatus: () => false,
    });
    wiring.ui.isShellMounted = true;
    return wiring;
  }

  it('同时接入 statusBannerProps 与 fileListProps，调用 repo_open_in_editor 且不裁剪路径', async () => {
    const wiring = createTestShellWiring();
    try {
      const repoId = 'repo-binding-a';
      const spacedPath = ' conflict/中文 文件 .txt ';
      const snap = makeConflictSnapshot(repoId, [spacedPath]);
      const gen = repoStore.selectRepo(repoId);
      expect(repoStore.applySnapshot(snap, { generation: gen })).toBe(true);

      const { statusBannerProps, fileListProps } = wiring.slotBindings;
      expect(typeof statusBannerProps.onOpenInEditor).toBe('function');
      expect(typeof fileListProps.onOpenInEditor).toBe('function');
      expect(statusBannerProps.onOpenInEditor).toBe(fileListProps.onOpenInEditor);

      const receivedRequests: OpenInEditorRequest[] = [];
      setIpcTransportAdapter({
        async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
          expect(command).toBe(IPC_COMMANDS.REPO_OPEN_IN_EDITOR);
          const req = (args ? Reflect.get(args, 'request') : undefined) as OpenInEditorRequest;
          receivedRequests.push(req);
          const res: OpenInEditorResult = {
            repoId: req.repoId,
            path: req.path,
            opened: true,
          };
          return res as T;
        },
      });

      await statusBannerProps.onOpenInEditor(spacedPath);
      await fileListProps.onOpenInEditor(spacedPath);
      expect(receivedRequests).toEqual([
        { repoId, path: spacedPath },
        { repoId, path: spacedPath },
      ]);
    } finally {
      wiring.dispose();
    }
  });

  it('跨入口（StatusBanner ↔ FileList）共享 pendingEditorPath 并阻止并发重入调用', async () => {
    const wiring = createTestShellWiring();
    try {
      const repoId = 'repo-shared-inflight';
      const snap = makeConflictSnapshot(repoId, ['src/c1.ts', 'src/c2.ts']);
      const gen = repoStore.selectRepo(repoId);
      expect(repoStore.applySnapshot(snap, { generation: gen })).toBe(true);

      const { statusBannerProps, fileListProps } = wiring.slotBindings;
      const deferred = createDeferred<OpenInEditorResult>();
      const sentPaths: string[] = [];

      setIpcTransportAdapter({
        async invoke<T>(_command: string, args?: Record<string, unknown>): Promise<T> {
          const req = (args ? Reflect.get(args, 'request') : undefined) as OpenInEditorRequest;
          sentPaths.push(req.path);
          return (await deferred.promise) as T;
        },
      });

      const firstOpen = statusBannerProps.onOpenInEditor('src/c1.ts');
      expect(statusBannerProps.pendingEditorPath).toBe('src/c1.ts');
      expect(fileListProps.pendingEditorPath).toBe('src/c1.ts');

      // 在途期间经另一入口打开另一冲突文件必须被拦截，绝不并发发起第二次 IPC
      await fileListProps.onOpenInEditor('src/c2.ts');
      expect(sentPaths).toEqual(['src/c1.ts']);

      deferred.resolve({ repoId, path: 'src/c1.ts', opened: true });
      await firstOpen;
      expect(statusBannerProps.pendingEditorPath).toBeNull();
      expect(fileListProps.pendingEditorPath).toBeNull();
    } finally {
      wiring.dispose();
    }
  });

  it('在途期间切换仓库或关闭仓库后，自动忽略旧仓过期失败与过期结果', async () => {
    const wiring = createTestShellWiring();
    try {
      const snapA = makeConflictSnapshot('repo-a', ['src/a.ts']);
      const snapB = makeConflictSnapshot('repo-b', ['src/b.ts']);
      const genA = repoStore.selectRepo('repo-a');
      expect(repoStore.applySnapshot(snapA, { generation: genA })).toBe(true);

      const deferredFail = createDeferred<OpenInEditorResult>();
      const deferredOk = createDeferred<OpenInEditorResult>();
      let callCount = 0;

      setIpcTransportAdapter({
        async invoke<T>(): Promise<T> {
          callCount += 1;
          return (callCount === 1 ? deferredFail.promise : deferredOk.promise) as Promise<T>;
        },
      });

      // 场景 1：A 仓发起请求后切换到 B 仓，旧仓失败应被静默忽略（绝不向新仓抛出）
      const pendingFail = wiring.slotBindings.statusBannerProps.onOpenInEditor('src/a.ts');
      const genB = repoStore.selectRepo('repo-b');
      expect(repoStore.applySnapshot(snapB, { generation: genB })).toBe(true);

      const staleError: CommandError = {
        code: 'IoError',
        message: '文件在工作区中不存在，无法用外部编辑器打开',
        retryable: true,
        details: null,
      };
      deferredFail.reject(staleError);
      await expect(pendingFail).resolves.toBeUndefined();

      // 场景 2：B 仓发起请求后关闭仓库（selectionGeneration 递增），旧仓返回的 opened:false 也应被忽略
      const pendingOk = wiring.slotBindings.fileListProps.onOpenInEditor('src/b.ts');
      repoStore.selectRepo(null);
      deferredOk.resolve({
        repoId: 'repo-b',
        path: 'src/b.ts',
        opened: false,
      });
      await expect(pendingOk).resolves.toBeUndefined();
    } finally {
      wiring.dispose();
    }
  });
});

describe('F2b StatusBanner 与 FileList 协调器防重入、重试与跨仓隔离', () => {
  it('StatusBanner 协调器在同时绑定 onRetryError 与 onOpenInEditor 时，重试 open_editor 优先复发编辑器打开', async () => {
    const snap = makeConflictSnapshot('repo-sb', ['src/conflict.ts']);
    const ctx = buildOperationContextFromSnapshot(snap);
    const coordinator = createStatusBannerActionCoordinator();
    coordinator.setRepoId('repo-sb');

    const editorCalls: string[] = [];
    const genericRetryCalls = vi.fn();

    const failErr: CommandError = {
      code: 'IoError',
      message: '文件在工作区中不存在，无法用外部编辑器打开',
      retryable: true,
      details: null,
    };

    const firstRes = await coordinator.execute(
      'open_editor',
      async () => {
        editorCalls.push('src/conflict.ts');
        throw failErr;
      },
      { targetPath: 'src/conflict.ts', context: ctx },
    );
    expect(firstRes.ok).toBe(false);
    expect(coordinator.getState().actionError?.message).toContain(
      '文件在工作区中不存在',
    );

    const retryRes = await coordinator.retry(
      snap,
      {
        onOpenInEditor: async (p) => {
          editorCalls.push(`retry:${p}`);
        },
        onRetryError: genericRetryCalls,
      },
      { context: ctx },
    );

    expect(retryRes.ok).toBe(true);
    expect(editorCalls).toEqual(['src/conflict.ts', 'retry:src/conflict.ts']);
    expect(genericRetryCalls).not.toHaveBeenCalled();
    expect(coordinator.getState().actionError).toBeNull();
  });

  it('FileList ConflictEditorLauncher 在途防重入、捕获中文错误并支持切仓隔离与清错', async () => {
    const states: ConflictEditorLaunchState[] = [];
    const launcher = createConflictEditorLauncher((next) => {
      states.push(next);
    });

    let currentRepoId: string | null = 'repo-fl-1';
    const deferred = createDeferred<void>();
    const invokedPaths: string[] = [];

    const firstPromise = launcher.open('src/c1.ts', {
      repoId: 'repo-fl-1',
      hasActiveRepo: true,
      isBusy: false,
      handler: async (p) => {
        invokedPaths.push(p);
        await deferred.promise;
      },
      getCurrentRepoId: () => currentRepoId,
    });

    expect(launcher.getState().pendingPath).toBe('src/c1.ts');

    // 在途期间重复点击必须被跳过（防重入）
    const reentrant = await launcher.open('src/c1.ts', {
      repoId: 'repo-fl-1',
      hasActiveRepo: true,
      isBusy: false,
      handler: async (p) => {
        invokedPaths.push(p);
      },
      getCurrentRepoId: () => currentRepoId,
    });
    expect(reentrant.skipped).toBe(true);
    expect(invokedPaths).toEqual(['src/c1.ts']);

    // 失败后呈现中文错误并记录 lastFailedPath
    deferred.reject({
      code: 'IoError',
      message: '文件在工作区中不存在，无法用外部编辑器打开',
      retryable: true,
      details: null,
    });
    const firstResult = await firstPromise;
    expect(firstResult.ok).toBe(false);
    expect(launcher.getState().pendingPath).toBeNull();
    expect(launcher.getState().lastFailedPath).toBe('src/c1.ts');
    expect(launcher.getState().error?.message).toBe(
      '文件在工作区中不存在，无法用外部编辑器打开',
    );

    // 清错后恢复干净态
    launcher.clearError();
    expect(launcher.getState().error).toBeNull();
    expect(launcher.getState().lastFailedPath).toBeNull();

    // 切仓重置后旧仓迟到失败不得污染新仓
    const staleDeferred = createDeferred<void>();
    const staleOpen = launcher.open('src/c1.ts', {
      repoId: 'repo-fl-1',
      hasActiveRepo: true,
      isBusy: false,
      handler: () => staleDeferred.promise,
      getCurrentRepoId: () => currentRepoId,
    });
    currentRepoId = 'repo-fl-2';
    launcher.reset();
    staleDeferred.reject(new Error('stale boom'));
    const staleOutcome = await staleOpen;
    expect(staleOutcome.stale).toBe(true);
    expect(launcher.getState().error).toBeNull();
    expect(launcher.getState().pendingPath).toBeNull();
    expect(states.length).toBeGreaterThan(0);

    // 确保焦点 store 不会因辅助测试泄漏
    const focus = createFocusStore({ actions: actionsStore });
    expect(focus.isBusy).toBe(false);
  });
});
