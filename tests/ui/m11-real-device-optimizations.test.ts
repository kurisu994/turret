// M1.1 真机异常与界面细节优化真实 App.svelte 端到端 UI 回归测试：
// 1. b06：app_bootstrap 返回 isolatedMode: true 时，打开 CloneDialog 后「前台交互认证」选项置灰不可选、自动选中非交互模式、显示提示文案，提交请求 authMode 为 nonInteractive；isolatedMode: false 保持现状；
// 2. UI-4：Push 非快进被拒后仅保留黄色 push-non-fast-forward-notice（带「先 Pull 整合」按钮），不再额外弹出红色 shell-notice-bar，Activity 记录照常保留，且关闭横幅 / Pull 整合成功 / 切分支 / 切仓状态清理不回归，其他 Push 失败正常弹红色顶部通知。

import { afterEach, describe, expect, it } from 'vitest';
import {
  DEFAULT_MAIN_LAYOUT,
  IPC_COMMANDS,
  setIpcTransportAdapter,
  type AppBootstrapResponse,
  type CommandError,
  type NativeWindowBridge,
  type RepoSnapshot,
} from '$lib/ipc';
import type {
  BookmarkStoreSnapshot,
  CloneRepoRequest,
  CloneRepoResponse,
  PullRequest,
  PushRequest,
  RefTreeSnapshot,
  SyncOperationResponse,
  WindowFocusRequest,
  WindowFocusResponse,
} from '$lib/ipc_m11';
import { draftStore } from '$stores/draft.svelte';
import { layoutStore } from '$stores/layout.svelte';
import { repoStore } from '$stores/repo.svelte';
import {
  compileClientSvelteComponent,
  createInMemorySvelteRenderer,
  flushMicrotasks,
  flushSync,
  mount,
  unmount,
  type TestChildNode,
  type TestElementNode,
} from './a-shared';

interface AppMountProps extends Record<string, unknown> {
  windowLabel?: string;
  windowBridge?: NativeWindowBridge | null;
}

function asIpcResult<T>(value: unknown): T {
  return value as T;
}

async function flushAsyncTicks(rounds = 14): Promise<void> {
  await flushMicrotasks(rounds);
  flushSync();
}

function sleepMs(ms: number): Promise<void> {
  return new Promise((resolve) => {
    setTimeout(resolve, ms);
  });
}

function makeBootstrap(isolatedMode: boolean): AppBootstrapResponse {
  return {
    appName: 'Turret',
    appVersion: '0.1.0-test',
    platform: 'macos',
    arch: 'aarch64',
    appDataDir: '/tmp/turret-m11-opt-ui-data',
    defaultLayout: { ...DEFAULT_MAIN_LAYOUT },
    gitAvailable: true,
    gitVersion: 'git version 2.54.0',
    isolatedMode,
    diffThresholds: {
      maxDiffLines: 3000,
      maxDiffBytes: 524288,
      maxDiffLineChars: 2000,
      diffChunkMaxLines: 500,
      diffChunkMaxBytes: 131072,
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

function makeSnapshot(
  repoId: string,
  overrides: Partial<RepoSnapshot> = {},
): RepoSnapshot {
  return {
    repoId,
    worktreePath: `/tmp/${repoId}`,
    gitDirPath: `/tmp/${repoId}/.git`,
    stateVersion: 5,
    indexVersion: 2,
    headKind: 'Normal',
    headBranch: 'main',
    headOid: 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa',
    operationKind: 'None',
    operationStep: null,
    operationTotal: null,
    conflictCount: 0,
    conflictedPaths: [],
    files: [],
    allowedActions: {
      hasStagedChanges: false,
      canCommit: false,
      canStage: false,
      canUnstage: false,
      canContinueOperation: false,
      canSkipOperation: false,
      canAbortOperation: false,
      canCreateBranchAtHead: true,
    },
    ...overrides,
  };
}

function makeRefs(
  repoId: string,
  stateVersion: number,
  branchName = 'main',
  headOid = 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa',
): RefTreeSnapshot {
  return {
    repoId,
    stateVersion,
    headRef: `refs/heads/${branchName}`,
    headOid,
    dirty: false,
    lastFetchTimestampMs: null,
    localBranches: [
      {
        fullName: `refs/heads/${branchName}`,
        shortName: branchName,
        kind: 'LocalBranch',
        targetOid: headOid,
        isHead: true,
        upstreamFullName: `refs/remotes/origin/${branchName}`,
        aheadBehind: { ahead: 1, behind: 1, diverged: true },
        remoteName: 'origin',
      },
      {
        fullName: 'refs/heads/feature/other',
        shortName: 'feature/other',
        kind: 'LocalBranch',
        targetOid: 'cccccccccccccccccccccccccccccccccccccccc',
        isHead: false,
        upstreamFullName: null,
        aheadBehind: null,
        remoteName: null,
      },
    ],
    remoteBranches: [],
    tags: [],
  };
}

function findOptionByValue(
  selectEl: TestElementNode,
  optionValue: string,
): TestElementNode | null {
  const stack: TestChildNode[] = [...selectEl.children];
  while (stack.length > 0) {
    const cur = stack.shift()!;
    if (!('tagName' in cur)) {
      continue;
    }
    if (
      cur.tagName === 'OPTION' &&
      (cur.getAttribute('value') === optionValue || cur.value === optionValue)
    ) {
      return cur;
    }
    stack.push(...cur.children);
  }
  return null;
}

async function openRepoThroughToolbar(
  host: ReturnType<typeof createInMemorySvelteRenderer>,
  root: TestElementNode,
  repoPath: string,
): Promise<void> {
  await sleepMs(95);
  host.dispatchEvent(host.findByTestId(root, 'toolbar-btn-open-repo')!, 'click');
  await flushAsyncTicks(6);
  const input = host.findByTestId(root, 'toolbar-open-repo-input')!;
  input.value = repoPath;
  host.dispatchEvent(input, 'input');
  await sleepMs(95);
  host.dispatchEvent(host.findByTestId(root, 'toolbar-open-repo-prompt')!, 'submit');
  await flushAsyncTicks(16);
}

afterEach(() => {
  setIpcTransportAdapter(null);
  repoStore.reset();
  draftStore.reset();
  layoutStore.reset();
});

describe('M1.1 真机优化端到端 UI 回归（App.svelte）', () => {
  it('b06：D0 隔离模式启动时 Clone 弹窗置灰前台交互认证并自动提交非交互模式，非隔离模式保持默认前台交互', async () => {
    for (const isolated of [true, false]) {
      const cloneRequests: CloneRepoRequest[] = [];
      setIpcTransportAdapter({
        async invoke<T>(
          command: string,
          args?: Record<string, unknown>,
        ): Promise<T> {
          if (command === IPC_COMMANDS.PING) {
            const req = args?.request as { nonce: string };
            return asIpcResult<T>({
              pong: 'pong',
              nonce: req.nonce,
              serverTimestampMs: Date.now(),
              platform: 'macos',
            });
          }
          if (command === IPC_COMMANDS.APP_BOOTSTRAP) {
            return asIpcResult<T>(makeBootstrap(isolated));
          }
          if (command === IPC_COMMANDS.BOOKMARKS_LIST) {
            return asIpcResult<T>(makeEmptyBookmarks());
          }
          if (command === IPC_COMMANDS.LAYOUT_LOAD) {
            return asIpcResult<T>({ ...DEFAULT_MAIN_LAYOUT });
          }
          if (command === IPC_COMMANDS.LAYOUT_SAVE) {
            return asIpcResult<T>(undefined);
          }
          if (command === IPC_COMMANDS.REPO_CLONE) {
            const req = args?.request as CloneRepoRequest;
            cloneRequests.push(req);
            const resp: CloneRepoResponse = {
              operationId: req.operationId,
              terminalKind: 'failed',
              repoId: null,
              worktreePath: null,
              cleanupStatus: 'Cleaned',
              retainedTempPath: null,
            };
            return asIpcResult<T>(resp);
          }
          if (command === IPC_COMMANDS.ACTION_DISPATCH) {
            const actionId =
              typeof args?.actionId === 'string' ? args.actionId : '';
            if (actionId.startsWith('dialog.pick_directory')) {
              return asIpcResult<T>({ status: 'unsupported' });
            }
            if (actionId === 'ai.secret.status') {
              return asIpcResult<T>({
                configured: false,
                confirmedConfigVersion: 0,
                activeConfigVersion: null,
                hasBoundEndpoint: false,
                boundEndpointFingerprint: null,
                endpointBindingRequired: false,
              });
            }
            return asIpcResult<T>(null);
          }
          return asIpcResult<T>(null);
        },
      });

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
        await flushAsyncTicks(16);

        // 未打开仓库默认位于 Bookmarks 视图，点击「克隆仓库」打开 CloneDialog
        const openCloneBtn = host.findByTestId(root, 'bookmarks-clone-btn')!;
        expect(openCloneBtn).not.toBeNull();
        host.dispatchEvent(openCloneBtn, 'click');
        await flushAsyncTicks(8);

        expect(host.findByTestId(root, 'clone-dialog')).not.toBeNull();
        const selectEl = host.findByTestId(root, 'clone-auth-mode-select')!;
        const fgOption = findOptionByValue(selectEl, 'foregroundInteractive')!;
        expect(fgOption).not.toBeNull();
        const hintEl = host.findByTestId(root, 'clone-isolated-auth-hint');

        if (isolated) {
          expect(fgOption.disabled).toBe(true);
          expect(selectEl.value).toBe('nonInteractive');
          expect(hintEl).not.toBeNull();
          expect(host.getTextContent(hintEl!)).toContain(
            '隔离验收环境已禁用交互认证，已自动使用非交互模式',
          );
          // 尝试切回前台交互仍保持非交互
          selectEl.value = 'foregroundInteractive';
          host.dispatchEvent(selectEl, 'change');
          await flushAsyncTicks(4);
        } else {
          expect(fgOption.disabled).toBe(false);
          expect(selectEl.value).toBe('foregroundInteractive');
          expect(hintEl).toBeNull();
        }

        const remoteInput = host.findByTestId(root, 'clone-remote-url-input')!;
        remoteInput.value = 'https://example.com/org/demo.git';
        host.dispatchEvent(remoteInput, 'input');
        const targetInput = host.findByTestId(root, 'clone-target-path-input')!;
        targetInput.value = '/tmp/turret-b06-target';
        host.dispatchEvent(targetInput, 'input');
        await flushAsyncTicks(4);

        host.dispatchEvent(host.findByTestId(root, 'clone-submit-btn')!, 'click');
        await flushAsyncTicks(12);

        expect(cloneRequests).toHaveLength(1);
        expect(cloneRequests[0].authMode).toBe(
          isolated ? 'nonInteractive' : 'foregroundInteractive',
        );
      } finally {
        if (mounted !== null) {
          unmount(mounted);
        }
        restoreGlobals();
        setIpcTransportAdapter(null);
        repoStore.reset();
        draftStore.reset();
        layoutStore.reset();
      }
    }
  });

  it('UI-4：Push 非快进被拒仅保留黄色横幅与 Activity 记录、无重复红色顶部通知，且关闭/Pull/切分支/切仓清理与其他失败通知不回归', async () => {
    const repoAId = 'repo-ui4-a';
    const repoBId = 'repo-ui4-b';
    let snapA = makeSnapshot(repoAId, { stateVersion: 5 });
    let refsA = makeRefs(repoAId, 5, 'main', snapA.headOid!);
    const snapB = makeSnapshot(repoBId, { stateVersion: 3 });
    const refsB = makeRefs(repoBId, 3, 'main', snapB.headOid!);
    let pushBehavior: 'nff' | 'error' = 'nff';
    const pullCalls: PullRequest[] = [];
    const pushCalls: PushRequest[] = [];

    setIpcTransportAdapter({
      async invoke<T>(
        command: string,
        args?: Record<string, unknown>,
      ): Promise<T> {
        if (command === IPC_COMMANDS.PING) {
          const req = args?.request as { nonce: string };
          return asIpcResult<T>({
            pong: 'pong',
            nonce: req.nonce,
            serverTimestampMs: Date.now(),
            platform: 'macos',
          });
        }
        if (command === IPC_COMMANDS.APP_BOOTSTRAP) {
          return asIpcResult<T>(makeBootstrap(false));
        }
        if (command === IPC_COMMANDS.BOOKMARKS_LIST) {
          return asIpcResult<T>(makeEmptyBookmarks());
        }
        if (command === IPC_COMMANDS.LAYOUT_LOAD) {
          return asIpcResult<T>({ ...DEFAULT_MAIN_LAYOUT });
        }
        if (command === IPC_COMMANDS.LAYOUT_SAVE) {
          return asIpcResult<T>(undefined);
        }
        if (command === IPC_COMMANDS.WINDOW_FOCUS_OR_OPEN_REPO) {
          const req = args?.request as WindowFocusRequest;
          const targetSnap = req.path.includes(repoBId) ? snapB : snapA;
          const resp: WindowFocusResponse = {
            outcome: 'OpenedNew',
            windowLabel: req.preferredWindowLabel ?? 'main',
            repoId: targetSnap.repoId,
            canonicalWorktreePath: targetSnap.worktreePath,
            canonicalGitDirPath: targetSnap.gitDirPath,
            snapshot: structuredClone(targetSnap),
          };
          return asIpcResult<T>(resp);
        }
        if (command === IPC_COMMANDS.REPO_OPEN) {
          const targetPath = typeof args?.path === 'string' ? args.path : '';
          return asIpcResult<T>(targetPath.includes(repoBId) ? snapB : snapA);
        }
        if (command === IPC_COMMANDS.REPO_GET_SNAPSHOT) {
          const id = typeof args?.repoId === 'string' ? args.repoId : repoAId;
          return asIpcResult<T>(id === repoBId ? snapB : snapA);
        }
        if (command === IPC_COMMANDS.REPO_LIST_REFS) {
          const req = args?.request as { repoId: string };
          return asIpcResult<T>(req.repoId === repoBId ? refsB : refsA);
        }
        if (command === IPC_COMMANDS.REPO_PUSH) {
          const req = args?.request as PushRequest;
          pushCalls.push(req);
          if (pushBehavior === 'error') {
            const err: CommandError = {
              code: 'GitCliFailed',
              message: 'fatal: remote hung up unexpectedly',
              retryable: true,
              details: null,
            };
            throw err;
          }
          const resp: SyncOperationResponse = {
            operationId: req.operationId,
            snapshot: snapA,
            refs: refsA,
            hasConflicts: false,
            rejectedNonFastForward: true,
            diagnosticOutput: '! [rejected] main -> main (non-fast-forward)',
          };
          return asIpcResult<T>(resp);
        }
        if (command === IPC_COMMANDS.REPO_PULL) {
          const req = args?.request as PullRequest;
          pullCalls.push(req);
          snapA = makeSnapshot(repoAId, {
            stateVersion: snapA.stateVersion + 1,
            headOid: 'bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb',
          });
          refsA = makeRefs(repoAId, snapA.stateVersion, 'main', snapA.headOid!);
          const resp: SyncOperationResponse = {
            operationId: req.operationId,
            snapshot: snapA,
            refs: refsA,
            hasConflicts: false,
            rejectedNonFastForward: false,
            diagnosticOutput: 'Updating aaa..bbb\nFast-forward',
          };
          return asIpcResult<T>(resp);
        }
        if (command === IPC_COMMANDS.REPO_CHECKOUT_REF) {
          snapA = makeSnapshot(repoAId, {
            stateVersion: snapA.stateVersion + 1,
            headBranch: 'feature/other',
            headOid: 'cccccccccccccccccccccccccccccccccccccccc',
          });
          refsA = makeRefs(
            repoAId,
            snapA.stateVersion,
            'feature/other',
            snapA.headOid!,
          );
          return asIpcResult<T>({
            operationId: 'op-checkout-ui4',
            snapshot: snapA,
            refs: refsA,
            hasConflicts: false,
            diagnosticOutput: "Switched to branch 'feature/other'",
          });
        }
        if (command === IPC_COMMANDS.ACTION_DISPATCH) {
          const actionId =
            typeof args?.actionId === 'string' ? args.actionId : '';
          if (actionId === 'ai.secret.status') {
            return asIpcResult<T>({
              configured: false,
              confirmedConfigVersion: 0,
              activeConfigVersion: null,
              hasBoundEndpoint: false,
              boundEndpointFingerprint: null,
              endpointBindingRequired: false,
            });
          }
          return asIpcResult<T>(null);
        }
        return asIpcResult<T>(null);
      },
    });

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
      await flushAsyncTicks(16);

      // 打开仓库 A
      await openRepoThroughToolbar(host, root, `/tmp/${repoAId}`);

      const expectNoElement = (testId: string, stage: string): void => {
        const el = host.findByTestId(root, testId);
        expect(
          el === null ? null : `[${stage}] ${testId}: ${host.getTextContent(el)}`,
        ).toBeNull();
      };

      // 1. 触发 Push 非快进拒推：仅保留黄色横幅（带「先 Pull 整合」），绝不弹出红色 shell-notice-bar
      host.dispatchEvent(host.findByTestId(root, 'toolbar-push-btn')!, 'click');
      await flushAsyncTicks(14);

      expect(pushCalls).toHaveLength(1);
      expect(host.findByTestId(root, 'push-non-fast-forward-notice') !== null).toBe(true);
      expect(host.findByTestId(root, 'push-pull-first-btn') !== null).toBe(true);
      expectNoElement('shell-notice-bar', 'push-nff-first');

      // Activity 面板照常记录非快进失败与输出
      host.dispatchEvent(host.findByTestId(root, 'toolbar-activity-toggle')!, 'click');
      await flushAsyncTicks(8);
      const activityPanel = host.findByTestId(root, 'activity-slot')!;
      expect(host.getTextContent(activityPanel)).toContain('非快进');
      host.dispatchEvent(host.findByTestId(root, 'toolbar-activity-toggle')!, 'click');
      await flushAsyncTicks(4);

      // 2. 点击「关闭」按钮可关闭黄色横幅
      host.dispatchEvent(host.findByTestId(root, 'push-nff-dismiss-btn')!, 'click');
      await flushAsyncTicks(6);
      expectNoElement('push-non-fast-forward-notice', 'after-dismiss');

      // 3. 再次非快进拒推后点击「先 Pull 整合」，Pull 成功后黄色横幅自动清理
      await sleepMs(95);
      host.dispatchEvent(host.findByTestId(root, 'toolbar-push-btn')!, 'click');
      await flushAsyncTicks(14);
      expect(host.findByTestId(root, 'push-non-fast-forward-notice') !== null).toBe(true);
      expectNoElement('shell-notice-bar', 'push-nff-second');

      host.dispatchEvent(host.findByTestId(root, 'push-pull-first-btn')!, 'click');
      await flushAsyncTicks(16);
      expect(pullCalls).toHaveLength(1);
      expectNoElement('push-non-fast-forward-notice', 'after-pull-success');

      // 4. 再次非快进拒推后切分支（headBranch 变更），黄色横幅自动失效清理
      await sleepMs(95);
      host.dispatchEvent(host.findByTestId(root, 'toolbar-push-btn')!, 'click');
      await flushAsyncTicks(14);
      expect(host.findByTestId(root, 'push-non-fast-forward-notice') !== null).toBe(true);

      snapA = makeSnapshot(repoAId, {
        stateVersion: snapA.stateVersion + 1,
        headBranch: 'feature/other',
        headOid: 'cccccccccccccccccccccccccccccccccccccccc',
      });
      refsA = makeRefs(
        repoAId,
        snapA.stateVersion,
        'feature/other',
        snapA.headOid!,
      );
      expect(
        repoStore.applySnapshot(snapA, {
          generation: repoStore.selectionGeneration,
        }),
      ).toBe(true);
      await flushAsyncTicks(10);
      expectNoElement('push-non-fast-forward-notice', 'after-branch-switch');

      // 5. 切回 main 再次非快进拒推后切到仓库 B，黄色横幅按仓库隔离自动消失
      snapA = makeSnapshot(repoAId, {
        stateVersion: snapA.stateVersion + 1,
        headBranch: 'main',
        headOid: 'bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb',
      });
      refsA = makeRefs(repoAId, snapA.stateVersion, 'main', snapA.headOid!);
      expect(
        repoStore.applySnapshot(snapA, {
          generation: repoStore.selectionGeneration,
        }),
      ).toBe(true);
      await flushAsyncTicks(10);
      await sleepMs(95);
      host.dispatchEvent(host.findByTestId(root, 'toolbar-push-btn')!, 'click');
      await flushAsyncTicks(14);
      expect(host.findByTestId(root, 'push-non-fast-forward-notice') !== null).toBe(true);

      await openRepoThroughToolbar(host, root, `/tmp/${repoBId}`);
      expectNoElement('push-non-fast-forward-notice', 'after-repo-switch');

      // 6. 切回仓库 A 发生普通 Push 错误（非 NFF）时，顶部红色通知照常显示；随后再次非快进拒推必须清掉该旧红条（P1-02）
      await openRepoThroughToolbar(host, root, `/tmp/${repoAId}`);
      pushBehavior = 'error';
      await sleepMs(95);
      host.dispatchEvent(host.findByTestId(root, 'toolbar-push-btn')!, 'click');
      await flushAsyncTicks(14);
      const errNotice = host.findByTestId(root, 'shell-notice-bar');
      expect(errNotice !== null).toBe(true);
      expect(errNotice!.getAttribute('data-notice-level')).toBe('error');
      expect(host.getTextContent(errNotice!)).toContain('remote hung up unexpectedly');

      pushBehavior = 'nff';
      await sleepMs(95);
      host.dispatchEvent(host.findByTestId(root, 'toolbar-push-btn')!, 'click');
      await flushAsyncTicks(14);
      expect(host.findByTestId(root, 'push-non-fast-forward-notice') !== null).toBe(true);
      expectNoElement('shell-notice-bar', 'after-error-then-nff');
    } finally {
      if (mounted !== null) {
        unmount(mounted);
      }
      restoreGlobals();
    }
  });

  const runDelayedBootstrapTest = async (
    mode: 'isolated_true' | 'legacy_missing_field',
  ): Promise<void> => {
    let resolveBootstrap: ((value: AppBootstrapResponse) => void) | null = null;
    const cloneRequests: CloneRepoRequest[] = [];

    setIpcTransportAdapter({
      async invoke<T>(
        command: string,
        args?: Record<string, unknown>,
      ): Promise<T> {
        if (command === IPC_COMMANDS.PING) {
          const req = args?.request as { nonce: string };
          return asIpcResult<T>({
            pong: 'pong',
            nonce: req.nonce,
            serverTimestampMs: Date.now(),
            platform: 'macos',
          });
        }
        if (command === IPC_COMMANDS.APP_BOOTSTRAP) {
          return await new Promise<T>((resolve) => {
            resolveBootstrap = (value) => resolve(asIpcResult<T>(value));
          });
        }
        if (command === IPC_COMMANDS.BOOKMARKS_LIST) {
          return asIpcResult<T>(makeEmptyBookmarks());
        }
        if (command === IPC_COMMANDS.LAYOUT_LOAD) {
          return asIpcResult<T>({ ...DEFAULT_MAIN_LAYOUT });
        }
        if (command === IPC_COMMANDS.LAYOUT_SAVE) {
          return asIpcResult<T>(undefined);
        }
        if (command === IPC_COMMANDS.REPO_CLONE) {
          const req = args?.request as CloneRepoRequest;
          cloneRequests.push(req);
          return asIpcResult<T>({
            operationId: req.operationId,
            terminalKind: 'failed',
            repoId: null,
            worktreePath: null,
            cleanupStatus: 'Cleaned',
            retainedTempPath: null,
          } satisfies CloneRepoResponse);
        }
        if (command === IPC_COMMANDS.ACTION_DISPATCH) {
          const actionId =
            typeof args?.actionId === 'string' ? args.actionId : '';
          if (actionId === 'ai.secret.status') {
            return asIpcResult<T>({
              configured: false,
              confirmedConfigVersion: 0,
              activeConfigVersion: null,
              hasBoundEndpoint: false,
              boundEndpointFingerprint: null,
              endpointBindingRequired: false,
            });
          }
          return asIpcResult<T>(null);
        }
        return asIpcResult<T>(null);
      },
    });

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
      await flushAsyncTicks(8);

      // 1. app_bootstrap 尚未返回时打开 CloneDialog：必须锁定认证选择与提交，不把未就绪当作非隔离
      host.dispatchEvent(host.findByTestId(root, 'bookmarks-clone-btn')!, 'click');
      await flushAsyncTicks(6);

      const selectEl = host.findByTestId(root, 'clone-auth-mode-select')!;
      const submitBtn = host.findByTestId(root, 'clone-submit-btn')!;
      expect(host.findByTestId(root, 'clone-isolation-pending-hint')).not.toBeNull();
      expect(selectEl.disabled).toBe(true);
      expect(submitBtn.disabled).toBe(true);

      const remoteInput = host.findByTestId(root, 'clone-remote-url-input')!;
      remoteInput.value = 'https://example.com/org/delayed.git';
      host.dispatchEvent(remoteInput, 'input');
      const targetInput = host.findByTestId(root, 'clone-target-path-input')!;
      targetInput.value = '/tmp/turret-delayed-bootstrap-target';
      host.dispatchEvent(targetInput, 'input');
      await flushAsyncTicks(4);

      host.dispatchEvent(submitBtn, 'click');
      await flushAsyncTicks(6);
      expect(cloneRequests).toHaveLength(0);

      // 2. 放行延迟到达的 app_bootstrap 响应
      expect(resolveBootstrap).not.toBeNull();
      if (mode === 'isolated_true') {
        resolveBootstrap!(makeBootstrap(true));
      } else {
        const legacyResp = makeBootstrap(false);
        delete legacyResp.isolatedMode;
        resolveBootstrap!(legacyResp);
      }
      await flushAsyncTicks(14);

      expect(host.findByTestId(root, 'clone-isolation-pending-hint')).toBeNull();
      expect(selectEl.disabled).toBe(false);
      expect(submitBtn.disabled).toBe(false);

      const fgOption = findOptionByValue(selectEl, 'foregroundInteractive')!;
      if (mode === 'isolated_true') {
        expect(fgOption.disabled).toBe(true);
        expect(selectEl.value).toBe('nonInteractive');
        expect(host.findByTestId(root, 'clone-isolated-auth-hint')).not.toBeNull();
      } else {
        expect(fgOption.disabled).toBe(false);
        expect(selectEl.value).toBe('foregroundInteractive');
        expect(host.findByTestId(root, 'clone-isolated-auth-hint')).toBeNull();
      }

      host.dispatchEvent(submitBtn, 'click');
      await flushAsyncTicks(12);
      expect(cloneRequests).toHaveLength(1);
      expect(cloneRequests[0].authMode).toBe(
        mode === 'isolated_true' ? 'nonInteractive' : 'foregroundInteractive',
      );
    } finally {
      if (mounted !== null) {
        unmount(mounted);
      }
      restoreGlobals();
    }
  };

  it('P2-03：冷启动延迟 app_bootstrap 返回前锁定克隆认证选择与提交，返回 isolatedMode=true 后强制非交互', async () => {
    await runDelayedBootstrapTest('isolated_true');
  });

  it('P2-03：冷启动延迟 app_bootstrap 返回旧版缺失 isolatedMode 响应后按非隔离兼容允许前台交互', async () => {
    await runDelayedBootstrapTest('legacy_missing_field');
  });

  it('P1-02 与 P2-08：App.svelte 完整验证成功→拒推清除绿色通知、拒推叠加刷新失败在黄色横幅合并展示刷新告警且无重复红条', async () => {
    const repoId = 'repo-p1-02-p2-08';
    let snap = makeSnapshot(repoId, { stateVersion: 5 });
    let refs = makeRefs(repoId, 5, 'main', snap.headOid!);
    let pushScenario: 'success' | 'nff_with_refresh_failure' = 'success';
    let rescanCount = 0;
    let holdRescan = false;
    let pendingRescan:
      | { resolve: (value: RepoSnapshot) => void; reject: (err: unknown) => void }
      | null = null;

    setIpcTransportAdapter({
      async invoke<T>(
        command: string,
        args?: Record<string, unknown>,
      ): Promise<T> {
        if (command === IPC_COMMANDS.PING) {
          const req = args?.request as { nonce: string };
          return asIpcResult<T>({
            pong: 'pong',
            nonce: req.nonce,
            serverTimestampMs: Date.now(),
            platform: 'macos',
          });
        }
        if (command === IPC_COMMANDS.APP_BOOTSTRAP) {
          return asIpcResult<T>(makeBootstrap(false));
        }
        if (command === IPC_COMMANDS.BOOKMARKS_LIST) {
          return asIpcResult<T>(makeEmptyBookmarks());
        }
        if (command === IPC_COMMANDS.LAYOUT_LOAD) {
          return asIpcResult<T>({ ...DEFAULT_MAIN_LAYOUT });
        }
        if (command === IPC_COMMANDS.LAYOUT_SAVE) {
          return asIpcResult<T>(undefined);
        }
        if (command === IPC_COMMANDS.WINDOW_FOCUS_OR_OPEN_REPO) {
          const req = args?.request as WindowFocusRequest;
          return asIpcResult<T>({
            outcome: 'OpenedNew',
            windowLabel: req.preferredWindowLabel ?? 'main',
            repoId: snap.repoId,
            canonicalWorktreePath: snap.worktreePath,
            canonicalGitDirPath: snap.gitDirPath,
            snapshot: structuredClone(snap),
          } satisfies WindowFocusResponse);
        }
        if (command === IPC_COMMANDS.REPO_GET_SNAPSHOT) {
          rescanCount += 1;
          if (holdRescan) {
            return await new Promise<T>((resolve, reject) => {
              pendingRescan = {
                resolve: (value) => resolve(asIpcResult<T>(value)),
                reject,
              };
            });
          }
          return asIpcResult<T>(snap);
        }
        if (command === IPC_COMMANDS.REPO_LIST_REFS) {
          return asIpcResult<T>(refs);
        }
        if (command === IPC_COMMANDS.REPO_PUSH) {
          const req = args?.request as PushRequest;
          if (pushScenario === 'success') {
            snap = makeSnapshot(repoId, { stateVersion: snap.stateVersion + 1 });
            refs = makeRefs(repoId, snap.stateVersion, 'main', snap.headOid!);
            return asIpcResult<T>({
              operationId: req.operationId,
              snapshot: snap,
              refs,
              hasConflicts: false,
              rejectedNonFastForward: false,
              diagnosticOutput: 'To origin\n   aaa..bbb main -> main',
            } satisfies SyncOperationResponse);
          }
          return asIpcResult<T>({
            operationId: req.operationId,
            snapshot: snap,
            refs,
            hasConflicts: false,
            rejectedNonFastForward: true,
            refreshFailed: true,
            refreshError:
              '同步写入已成功，但后续引用树刷新失败：refs 刷新失败（index.lock 占用）',
            diagnosticOutput: '! [rejected] main -> main (non-fast-forward)',
          } satisfies SyncOperationResponse);
        }
        if (command === IPC_COMMANDS.ACTION_DISPATCH) {
          const actionId =
            typeof args?.actionId === 'string' ? args.actionId : '';
          if (actionId === 'ai.secret.status') {
            return asIpcResult<T>({
              configured: false,
              confirmedConfigVersion: 0,
              activeConfigVersion: null,
              hasBoundEndpoint: false,
              boundEndpointFingerprint: null,
              endpointBindingRequired: false,
            });
          }
          return asIpcResult<T>(null);
        }
        return asIpcResult<T>(null);
      },
    });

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
      await flushAsyncTicks(16);
      await openRepoThroughToolbar(host, root, `/tmp/${repoId}`);

      // 1. 第一次 Push 成功：顶部出现绿色成功通知
      host.dispatchEvent(host.findByTestId(root, 'toolbar-push-btn')!, 'click');
      await flushAsyncTicks(14);
      const okNotice = host.findByTestId(root, 'shell-notice-bar');
      expect(okNotice).not.toBeNull();
      expect(okNotice!.getAttribute('data-notice-level')).toBe('success');

      // 2. 第二次 Push 遭遇非快进拒推 + refreshFailed（含「同步写入已成功」原始前缀）：
      //    - 必须清除旧绿色 Push 成功通知（绝不残留互相矛盾的成功/拒推提示）
      //    - 不恢复重复的红色顶部拒推通知
      //    - 补偿刷新在途时黄色拒推横幅合并显示脱敏清洗后的刷新告警（绝不出现「同步写入已成功」）
      rescanCount = 0;
      holdRescan = true;
      pushScenario = 'nff_with_refresh_failure';
      await sleepMs(95);
      host.dispatchEvent(host.findByTestId(root, 'toolbar-push-btn')!, 'click');
      await flushAsyncTicks(16);

      expect(host.findByTestId(root, 'shell-notice-bar')).toBeNull();
      const nffBanner = host.findByTestId(root, 'push-non-fast-forward-notice');
      expect(nffBanner).not.toBeNull();
      expect(nffBanner!.getAttribute('data-refresh-failed')).toBe('true');
      expect(nffBanner!.getAttribute('data-refresh-status')).toBe('retrying');
      const refreshWarn = host.findByTestId(root, 'push-nff-refresh-warning');
      expect(refreshWarn).not.toBeNull();
      const warnText = host.getTextContent(refreshWarn!);
      expect(warnText).toContain('写后状态刷新失败');
      expect(warnText).toContain('index.lock 占用');
      expect(warnText).not.toContain('同步写入已成功');
      expect(rescanCount).toBeGreaterThanOrEqual(1);

      // 3. P2-06：放行补偿刷新成功后，刷新告警移除，但黄色非快进拒推横幅与「先 Pull 整合」仍保留
      expect(pendingRescan).not.toBeNull();
      pendingRescan!.resolve(snap);
      pendingRescan = null;
      await flushAsyncTicks(14);

      expect(host.findByTestId(root, 'push-non-fast-forward-notice')).not.toBeNull();
      expect(host.findByTestId(root, 'push-pull-first-btn')).not.toBeNull();
      expect(host.findByTestId(root, 'push-nff-refresh-warning')).toBeNull();

      // 4. P2-06：再次拒推且补偿刷新失败时，切换为中文手动刷新提示，不再停留在「正在尝试补偿刷新」
      await sleepMs(95);
      host.dispatchEvent(host.findByTestId(root, 'toolbar-push-btn')!, 'click');
      await flushAsyncTicks(16);
      expect(pendingRescan).not.toBeNull();
      pendingRescan!.reject({
        code: 'ExternalLock',
        message: '外部 index.lock 持续占用，补偿刷新失败',
        retryable: true,
        details: null,
      } satisfies CommandError);
      pendingRescan = null;
      holdRescan = false;
      await flushAsyncTicks(14);

      const failedWarn = host.findByTestId(root, 'push-nff-refresh-warning');
      expect(failedWarn).not.toBeNull();
      expect(failedWarn!.getAttribute('data-refresh-status')).toBe('failed');
      const failedWarnText = host.getTextContent(failedWarn!);
      expect(failedWarnText).toContain('补偿刷新均失败');
      expect(failedWarnText).toContain('手动核对仓库状态');
      expect(failedWarnText).not.toContain('正在尝试补偿刷新');
      expect(failedWarnText).not.toContain('同步写入已成功');
    } finally {
      if (mounted !== null) {
        unmount(mounted);
      }
      restoreGlobals();
    }
  });

  it('P1-02：App.svelte 端到端验证快照乱序（同 HEAD 较新快照 v12 先到、v11 非快进拒推后到）绝不同时残留推送成功通知与拒推横幅', async () => {
    const repoId = 'repo-p1-02-ooo-ui';
    const snapV11 = makeSnapshot(repoId, { stateVersion: 11 });
    const snapV12SameHead = makeSnapshot(repoId, { stateVersion: 12 });
    const refsV11 = makeRefs(repoId, 11, 'main', snapV11.headOid!);
    let pushRound = 0;

    setIpcTransportAdapter({
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        if (command === IPC_COMMANDS.PING) {
          const req = args?.request as { nonce: string };
          return asIpcResult<T>({
            pong: 'pong',
            nonce: req.nonce,
            serverTimestampMs: Date.now(),
            platform: 'macos',
          });
        }
        if (command === IPC_COMMANDS.APP_BOOTSTRAP) {
          return asIpcResult<T>(makeBootstrap(false));
        }
        if (command === IPC_COMMANDS.BOOKMARKS_LIST) {
          return asIpcResult<T>(makeEmptyBookmarks());
        }
        if (command === IPC_COMMANDS.LAYOUT_LOAD) {
          return asIpcResult<T>({ ...DEFAULT_MAIN_LAYOUT });
        }
        if (command === IPC_COMMANDS.LAYOUT_SAVE) {
          return asIpcResult<T>(undefined);
        }
        if (command === IPC_COMMANDS.WINDOW_FOCUS_OR_OPEN_REPO) {
          const req = args?.request as WindowFocusRequest;
          return asIpcResult<T>({
            outcome: 'OpenedNew',
            windowLabel: req.preferredWindowLabel ?? 'main',
            repoId: snapV11.repoId,
            canonicalWorktreePath: snapV11.worktreePath,
            canonicalGitDirPath: snapV11.gitDirPath,
            snapshot: structuredClone(snapV11),
          } satisfies WindowFocusResponse);
        }
        if (command === IPC_COMMANDS.REPO_GET_SNAPSHOT) {
          return asIpcResult<T>(repoStore.snapshot ?? snapV11);
        }
        if (command === IPC_COMMANDS.REPO_LIST_REFS) {
          return asIpcResult<T>(refsV11);
        }
        if (command === IPC_COMMANDS.REPO_PUSH) {
          const req = args?.request as PushRequest;
          pushRound += 1;
          if (pushRound === 1) {
            return asIpcResult<T>({
              operationId: req.operationId,
              snapshot: snapV11,
              refs: refsV11,
              hasConflicts: false,
              rejectedNonFastForward: false,
              diagnosticOutput: 'To origin\n   aaa..bbb main -> main',
            } satisfies SyncOperationResponse);
          }
          // 第 2 次 Push 在返回 v11 非快进拒推之前，同仓、同分支、同 HEAD 的较新快照 v12 已抢先落入 repoStore
          expect(
            repoStore.applySnapshot(snapV12SameHead, {
              generation: repoStore.selectionGeneration,
            }),
          ).toBe(true);
          return asIpcResult<T>({
            operationId: req.operationId,
            snapshot: snapV11,
            refs: refsV11,
            hasConflicts: false,
            rejectedNonFastForward: true,
            diagnosticOutput: '! [rejected] main -> main (non-fast-forward)',
          } satisfies SyncOperationResponse);
        }
        if (command === IPC_COMMANDS.ACTION_DISPATCH) {
          const actionId = typeof args?.actionId === 'string' ? args.actionId : '';
          if (actionId === 'ai.secret.status') {
            return asIpcResult<T>({
              configured: false,
              confirmedConfigVersion: 0,
              activeConfigVersion: null,
              hasBoundEndpoint: false,
              boundEndpointFingerprint: null,
              endpointBindingRequired: false,
            });
          }
          return asIpcResult<T>(null);
        }
        return asIpcResult<T>(null);
      },
    });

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
      await flushAsyncTicks(16);
      await openRepoThroughToolbar(host, root, `/tmp/${repoId}`);

      // 第 1 次 Push 成功：顶部出现绿色「推送成功」通知
      host.dispatchEvent(host.findByTestId(root, 'toolbar-push-btn')!, 'click');
      await flushAsyncTicks(14);
      expect(host.findByTestId(root, 'shell-notice-bar')?.getAttribute('data-notice-level')).toBe(
        'success',
      );

      // 第 2 次 Push：较新快照 v12（HEAD 不变）先到、旧 v11 拒推响应后到
      await sleepMs(95);
      host.dispatchEvent(host.findByTestId(root, 'toolbar-push-btn')!, 'click');
      await flushAsyncTicks(16);

      // 快照单调性保持 v12；旧绿色成功通知必须消失，仅展示黄色非快进拒推横幅
      expect(repoStore.snapshot?.stateVersion).toBe(12);
      expect(host.findByTestId(root, 'shell-notice-bar')).toBeNull();
      expect(host.findByTestId(root, 'push-non-fast-forward-notice')).not.toBeNull();
    } finally {
      if (mounted !== null) {
        unmount(mounted);
      }
      restoreGlobals();
    }
  });

  it('P2-01：App.svelte 冷启动 bootstrap 失败时保持前台认证与提交保护、展示中文错误并支持重试恢复', async () => {
    let bootstrapAttempt = 0;
    const cloneRequests: CloneRepoRequest[] = [];

    setIpcTransportAdapter({
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        if (command === IPC_COMMANDS.PING) {
          const req = args?.request as { nonce: string };
          return asIpcResult<T>({
            pong: 'pong',
            nonce: req.nonce,
            serverTimestampMs: Date.now(),
            platform: 'macos',
          });
        }
        if (command === IPC_COMMANDS.APP_BOOTSTRAP) {
          bootstrapAttempt += 1;
          if (bootstrapAttempt === 1) {
            const err: CommandError = {
              code: 'Internal',
              message: '后端引导服务暂不可用（mock-bootstrap-fail）',
              retryable: true,
              details: null,
            };
            throw err;
          }
          return asIpcResult<T>(makeBootstrap(true));
        }
        if (command === IPC_COMMANDS.BOOKMARKS_LIST) {
          return asIpcResult<T>(makeEmptyBookmarks());
        }
        if (command === IPC_COMMANDS.LAYOUT_LOAD) {
          return asIpcResult<T>({ ...DEFAULT_MAIN_LAYOUT });
        }
        if (command === IPC_COMMANDS.LAYOUT_SAVE) {
          return asIpcResult<T>(undefined);
        }
        if (command === IPC_COMMANDS.REPO_CLONE) {
          const req = args?.request as CloneRepoRequest;
          cloneRequests.push(req);
          return asIpcResult<T>({
            operationId: req.operationId,
            terminalKind: 'failed',
            repoId: null,
            worktreePath: null,
            cleanupStatus: 'Cleaned',
            retainedTempPath: null,
          } satisfies CloneRepoResponse);
        }
        if (command === IPC_COMMANDS.ACTION_DISPATCH) {
          const actionId = typeof args?.actionId === 'string' ? args.actionId : '';
          if (actionId === 'ai.secret.status') {
            return asIpcResult<T>({
              configured: false,
              confirmedConfigVersion: 0,
              activeConfigVersion: null,
              hasBoundEndpoint: false,
              boundEndpointFingerprint: null,
              endpointBindingRequired: false,
            });
          }
          return asIpcResult<T>(null);
        }
        return asIpcResult<T>(null);
      },
    });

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
      await flushAsyncTicks(16);

      expect(repoStore.bootstrapStatus).toBe('failed');
      host.dispatchEvent(host.findByTestId(root, 'bookmarks-clone-btn')!, 'click');
      await flushAsyncTicks(8);

      const selectEl = host.findByTestId(root, 'clone-auth-mode-select')!;
      const submitBtn = host.findByTestId(root, 'clone-submit-btn')!;
      const failedHint = host.findByTestId(root, 'clone-isolation-failed-hint')!;
      const retryBtn = host.findByTestId(root, 'clone-isolation-retry-btn')!;

      expect(failedHint).not.toBeNull();
      expect(host.getTextContent(failedHint)).toContain('运行环境初始化失败');
      expect(retryBtn).not.toBeNull();
      expect(selectEl.disabled).toBe(true);
      expect(submitBtn.disabled).toBe(true);

      const remoteInput = host.findByTestId(root, 'clone-remote-url-input')!;
      remoteInput.value = 'https://example.com/org/p201-retry.git';
      host.dispatchEvent(remoteInput, 'input');
      const targetInput = host.findByTestId(root, 'clone-target-path-input')!;
      targetInput.value = '/tmp/turret-p201-retry-target';
      host.dispatchEvent(targetInput, 'input');
      await flushAsyncTicks(4);

      host.dispatchEvent(submitBtn, 'click');
      await flushAsyncTicks(6);
      expect(cloneRequests).toHaveLength(0);

      // 点击「重试环境检测」，第二次 app_bootstrap 返回 isolatedMode: true -> 自动切非交互并解锁提交
      host.dispatchEvent(retryBtn, 'click');
      await flushAsyncTicks(16);

      expect(repoStore.bootstrapStatus).toBe('ready');
      expect(host.findByTestId(root, 'clone-isolation-failed-hint')).toBeNull();
      expect(host.findByTestId(root, 'clone-isolated-auth-hint')).not.toBeNull();
      expect(selectEl.disabled).toBe(false);
      expect(selectEl.value).toBe('nonInteractive');
      expect(submitBtn.disabled).toBe(false);

      host.dispatchEvent(submitBtn, 'click');
      await flushAsyncTicks(12);
      expect(cloneRequests).toHaveLength(1);
      expect(cloneRequests[0].authMode).toBe('nonInteractive');
    } finally {
      if (mounted !== null) {
        unmount(mounted);
      }
      restoreGlobals();
    }
  });

  it('P2-04：挂载 CommitListRow 验证 900px 窗口 + 380px 中栏反例与 1280px 窗口 + 280px 极窄中栏均按 CSS 一致规则折叠为 +N', async () => {
    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const rootCompact = host.createHostRoot();
    const rootNarrow = host.createHostRoot();
    let mountedCompact: Record<string, unknown> | null = null;
    let mountedNarrow: Record<string, unknown> | null = null;
    try {
      const ClientCommitListRow = await compileClientSvelteComponent<
        Record<string, unknown>
      >('src/components/commit-list/CommitListRow.svelte', host.renderer);

      const twoRefEntry = {
        oid: '3333333333333333333333333333333333333333',
        shortOid: '3333333',
        parentOids: ['2222222222222222222222222222222222222222'],
        subject: 'feat: verify commit ref badge folding matches css width',
        authorName: 'Kurisu',
        authorEmail: 'kurisu@example.invalid',
        authorTimestampSec: 1735300000,
        committerTimestampSec: 1735300000,
        isHead: false,
        isMerge: false,
        isRoot: false,
        refBadges: ['feature/abc', 'origin/main'],
      };

      // 1. 反例场景：900px 紧凑窗口、380px 中栏行宽（单泳道 26px 图列）-> 预算 141px，两枚 11 字符徽章折叠为 1 + (+1)
      mountedCompact = mount(ClientCommitListRow, {
        target: rootCompact,
        renderer: host.renderer,
        props: {
          entry: twoRefEntry,
          virtualIndex: 0,
          top: 0,
          size: 52,
          activeSelectedOid: null,
          refs: null,
          availableRowWidth: 380,
          windowWidth: 900,
          onMouseDown: () => {},
          onActivate: () => {},
          onListKeyDown: () => {},
        },
      });
      await flushAsyncTicks(6);

      const compactGroup = host.findByTestId(rootCompact, 'commit-ref-badges')!;
      const compactOverflow = host.findByTestId(
        rootCompact,
        'commit-ref-overflow-badge',
      );
      expect(compactGroup.getAttribute('data-group-budget-px')).toBe('141');
      expect(compactGroup.getAttribute('data-hidden-badge-count')).toBe('1');
      expect(compactOverflow).not.toBeNull();
      expect(host.getTextContent(compactOverflow!)).toBe('+1');
      expect(compactOverflow!.getAttribute('title')).toContain('origin/main');

      // 2. 宽窗口极窄中栏：1280px 窗口、280px 中栏行宽 -> 多徽章折叠为可见项 + (+N) 且保留隐藏引用全名
      mountedNarrow = mount(ClientCommitListRow, {
        target: rootNarrow,
        renderer: host.renderer,
        props: {
          entry: {
            ...twoRefEntry,
            oid: '4444444444444444444444444444444444444444',
            refBadges: [
              'HEAD -> main',
              'origin/main',
              'tag: v1.0.0-rc.1',
              'feature/long-branch-name',
            ],
            isHead: true,
          },
          virtualIndex: 0,
          top: 0,
          size: 52,
          activeSelectedOid: null,
          refs: null,
          availableRowWidth: 280,
          windowWidth: 1280,
          onMouseDown: () => {},
          onActivate: () => {},
          onListKeyDown: () => {},
        },
      });
      await flushAsyncTicks(6);

      const narrowGroup = host.findByTestId(rootNarrow, 'commit-ref-badges')!;
      const narrowOverflow = host.findByTestId(
        rootNarrow,
        'commit-ref-overflow-badge',
      );
      expect(Number(narrowGroup.getAttribute('data-hidden-badge-count'))).toBeGreaterThanOrEqual(
        2,
      );
      expect(narrowOverflow).not.toBeNull();
      expect(narrowOverflow!.getAttribute('title')).toContain('feature/long-branch-name');
    } finally {
      if (mountedCompact !== null) {
        unmount(mountedCompact);
      }
      if (mountedNarrow !== null) {
        unmount(mountedNarrow);
      }
      restoreGlobals();
    }
  });

  it('P1-01：App.svelte 端到端验证 Push 在途切分支（广播 feature v12 先到、响应 feature v11 拒推后到）绝不挂到新分支并清理旧绿色 Push 成功通知', async () => {
    const repoId = 'repo-p1-01-branch-switch-ui';
    const oidMain = 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa';
    const oidFeature = 'bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb';
    const snapMainV10 = makeSnapshot(repoId, {
      stateVersion: 10,
      headBranch: 'main',
      headOid: oidMain,
    });
    const snapFeatureV11 = makeSnapshot(repoId, {
      stateVersion: 11,
      headBranch: 'feature',
      headOid: oidFeature,
    });
    const snapFeatureV12 = makeSnapshot(repoId, {
      stateVersion: 12,
      headBranch: 'feature',
      headOid: oidFeature,
    });
    const refsMainV10 = makeRefs(repoId, 10, 'main', oidMain);
    const refsFeatureV12 = makeRefs(repoId, 12, 'feature', oidFeature);
    let pushRound = 0;

    setIpcTransportAdapter({
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        if (command === IPC_COMMANDS.PING) {
          const req = args?.request as { nonce: string };
          return asIpcResult<T>({
            pong: 'pong',
            nonce: req.nonce,
            serverTimestampMs: Date.now(),
            platform: 'macos',
          });
        }
        if (command === IPC_COMMANDS.APP_BOOTSTRAP) {
          return asIpcResult<T>(makeBootstrap(false));
        }
        if (command === IPC_COMMANDS.BOOKMARKS_LIST) {
          return asIpcResult<T>(makeEmptyBookmarks());
        }
        if (command === IPC_COMMANDS.LAYOUT_LOAD) {
          return asIpcResult<T>({ ...DEFAULT_MAIN_LAYOUT });
        }
        if (command === IPC_COMMANDS.LAYOUT_SAVE) {
          return asIpcResult<T>(undefined);
        }
        if (command === IPC_COMMANDS.WINDOW_FOCUS_OR_OPEN_REPO) {
          const req = args?.request as WindowFocusRequest;
          return asIpcResult<T>({
            outcome: 'OpenedNew',
            windowLabel: req.preferredWindowLabel ?? 'main',
            repoId: snapMainV10.repoId,
            canonicalWorktreePath: snapMainV10.worktreePath,
            canonicalGitDirPath: snapMainV10.gitDirPath,
            snapshot: structuredClone(snapMainV10),
          } satisfies WindowFocusResponse);
        }
        if (command === IPC_COMMANDS.REPO_GET_SNAPSHOT) {
          return asIpcResult<T>(repoStore.snapshot ?? snapMainV10);
        }
        if (command === IPC_COMMANDS.REPO_LIST_REFS) {
          return asIpcResult<T>(
            repoStore.snapshot?.headBranch === 'feature'
              ? refsFeatureV12
              : refsMainV10,
          );
        }
        if (command === IPC_COMMANDS.REPO_PUSH) {
          const req = args?.request as PushRequest;
          pushRound += 1;
          if (pushRound === 1) {
            return asIpcResult<T>({
              operationId: req.operationId,
              snapshot: snapMainV10,
              refs: refsMainV10,
              hasConflicts: false,
              rejectedNonFastForward: false,
              diagnosticOutput: 'To origin\n   000..aaa main -> main',
            } satisfies SyncOperationResponse);
          }
          // 在途外部切换至 feature：feature v12 先落入前端，随后返回写后重扫得到的 feature v11 拒推响应
          expect(
            repoStore.applySnapshot(snapFeatureV12, {
              generation: repoStore.selectionGeneration,
            }),
          ).toBe(true);
          return asIpcResult<T>({
            operationId: req.operationId,
            snapshot: snapFeatureV11,
            refs: makeRefs(repoId, 11, 'feature', oidFeature),
            hasConflicts: false,
            rejectedNonFastForward: true,
            diagnosticOutput: '! [rejected] main -> main (non-fast-forward)',
          } satisfies SyncOperationResponse);
        }
        if (command === IPC_COMMANDS.ACTION_DISPATCH) {
          const actionId = typeof args?.actionId === 'string' ? args.actionId : '';
          if (actionId === 'ai.secret.status') {
            return asIpcResult<T>({
              configured: false,
              confirmedConfigVersion: 0,
              activeConfigVersion: null,
              hasBoundEndpoint: false,
              boundEndpointFingerprint: null,
              endpointBindingRequired: false,
            });
          }
          return asIpcResult<T>(null);
        }
        return asIpcResult<T>(null);
      },
    });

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
      await flushAsyncTicks(16);
      await openRepoThroughToolbar(host, root, `/tmp/${repoId}`);

      // 1. 在 main 发起第 1 次 Push 成功，顶部展示绿色成功通知
      host.dispatchEvent(host.findByTestId(root, 'toolbar-push-btn')!, 'click');
      await flushAsyncTicks(14);
      expect(
        host.findByTestId(root, 'shell-notice-bar')?.getAttribute('data-notice-level'),
      ).toBe('success');

      // 2. 在 main 发起第 2 次 Push，等待期间外部切至 feature 且拒推响应返回 feature v11
      await sleepMs(95);
      host.dispatchEvent(host.findByTestId(root, 'toolbar-push-btn')!, 'click');
      await flushAsyncTicks(16);

      expect(repoStore.snapshot?.headBranch).toBe('feature');
      expect(repoStore.snapshot?.stateVersion).toBe(12);
      // 旧绿色 Push 成功通知必须清理，且绝不向 feature 挂载黄色拒推横幅与错误分支 Pull 快捷入口
      expect(host.findByTestId(root, 'shell-notice-bar')).toBeNull();
      expect(host.findByTestId(root, 'push-non-fast-forward-notice')).toBeNull();
      expect(host.findByTestId(root, 'push-pull-first-btn')).toBeNull();
    } finally {
      if (mounted !== null) {
        unmount(mounted);
      }
      restoreGlobals();
    }
  });

  it('P2-05：挂载 CommitListRow 验证 1280px / 280px 中栏 / 双泳道 / Merge 提交下 CSS 绑定 66px 预算、仅展示 +N 且标题保底 >= 96px', async () => {
    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const rootSingle = host.createHostRoot();
    const rootMulti = host.createHostRoot();
    let mountedSingle: Record<string, unknown> | null = null;
    let mountedMulti: Record<string, unknown> | null = null;
    try {
      const ClientCommitListRow = await compileClientSvelteComponent<
        Record<string, unknown>
      >('src/components/commit-list/CommitListRow.svelte', host.renderer);

      const baseMergeEntry = {
        oid: '6666666666666666666666666666666666666666',
        shortOid: '6666666',
        parentOids: [
          '5555555555555555555555555555555555555555',
          '4444444444444444444444444444444444444444',
        ],
        subject: 'Merge branch release/2026 into main with readable subject',
        authorName: 'Kurisu',
        authorEmail: 'kurisu@example.invalid',
        authorTimestampSec: 1735300000,
        committerTimestampSec: 1735300000,
        isHead: false,
        isMerge: true,
        isRoot: false,
      };

      // 1. 单枚超长徽章：style 真正绑定 66px max-width 约束（不再按 58% 占到 124px），标题保留 214 - 66 - 52 = 96px
      mountedSingle = mount(ClientCommitListRow, {
        target: rootSingle,
        renderer: host.renderer,
        props: {
          entry: {
            ...baseMergeEntry,
            refBadges: ['feature/super-long-merge-ref-badge-that-must-not-crowd-subject'],
          },
          virtualIndex: 0,
          top: 0,
          size: 52,
          activeSelectedOid: null,
          refs: null,
          graphMaxLanes: 2,
          availableRowWidth: 280,
          windowWidth: 1280,
          onMouseDown: () => {},
          onActivate: () => {},
          onListKeyDown: () => {},
        },
      });
      await flushAsyncTicks(6);

      const singleGroup = host.findByTestId(rootSingle, 'commit-ref-badges')!;
      expect(singleGroup.getAttribute('data-group-budget-px')).toBe('66');
      const singleStyle = singleGroup.getAttribute('style') ?? '';
      expect(singleStyle).toContain('--commit-ref-group-budget-px: 66px');
      expect(singleStyle).toContain(
        'max-width: min(var(--commit-ref-group-max-width), 66px)',
      );
      expect(host.findByTestId(rootSingle, 'commit-merge-badge')).not.toBeNull();

      // 2. 多枚徽章：1280px / 280px / 双泳道 / Merge 预算 66px，极窄空间仅展示 +N（无普通可见徽章）且保留全部引用全名
      mountedMulti = mount(ClientCommitListRow, {
        target: rootMulti,
        renderer: host.renderer,
        props: {
          entry: {
            ...baseMergeEntry,
            oid: '7777777777777777777777777777777777777777',
            refBadges: ['HEAD -> main', 'origin/main', 'tag: v1.0.0'],
            isHead: true,
          },
          virtualIndex: 0,
          top: 0,
          size: 52,
          activeSelectedOid: null,
          refs: null,
          graphMaxLanes: 2,
          availableRowWidth: 280,
          windowWidth: 1280,
          onMouseDown: () => {},
          onActivate: () => {},
          onListKeyDown: () => {},
        },
      });
      await flushAsyncTicks(6);

      const multiGroup = host.findByTestId(rootMulti, 'commit-ref-badges')!;
      const multiOverflow = host.findByTestId(
        rootMulti,
        'commit-ref-overflow-badge',
      )!;
      expect(multiGroup.getAttribute('data-group-budget-px')).toBe('66');
      expect(multiGroup.getAttribute('data-hidden-badge-count')).toBe('3');
      expect(host.findByTestId(rootMulti, 'commit-ref-badge')).toBeNull();
      expect(multiOverflow).not.toBeNull();
      expect(host.getTextContent(multiOverflow)).toBe('+3');
      expect(multiOverflow.getAttribute('title')).toContain('HEAD -> main');
      expect(multiOverflow.getAttribute('title')).toContain('origin/main');
      expect(multiOverflow.getAttribute('title')).toContain('tag: v1.0.0');
    } finally {
      if (mountedSingle !== null) {
        unmount(mountedSingle);
      }
      if (mountedMulti !== null) {
        unmount(mountedMulti);
      }
      restoreGlobals();
    }
  });
});
