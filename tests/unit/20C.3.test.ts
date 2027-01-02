// Milestone 2 Wave 1B（20C.3）单元测试：
// 覆盖 undo.svelte.ts 按仓隔离与并发竞态丢弃、硬阻断 vs 外部二次修改覆盖确认、取消安全、StaleState 自动重验、
// 文本焦点优先判定与键盘路由（macOS/Windows）、edit.redo 不拦截原生重做、原生菜单同步及预览纯展示模型。

import { afterEach, describe, expect, it, vi } from 'vitest';
import type { CommandError, RepoSnapshot } from '$lib/ipc';
import {
  UNDO_ACTION_KINDS,
  UNDO_EXTERNAL_CHANGE_KINDS,
  UNDO_REVALIDATION_TOKEN_PREFIX,
  UNDO_SCOPE_ITEM_KINDS,
  type ExecuteUndoRequest,
  type ExecuteUndoResponse,
  type UndoEntrySummary,
  type UndoPreviewRequest,
  type UndoPreviewResponse,
  type UndoStateRequest,
  type UndoStateResponse,
} from '$lib/ipc_m2';
import { actionsStore } from '$stores/actions.svelte';
import { createFocusStore } from '$stores/focus.svelte';
import { repoStore } from '$stores/repo.svelte';
import {
  canSubmitUndoPreview,
  createUndoStore,
  generateUndoOperationId,
  inspectUndoExecutionRecovery,
  previewRequiresOverwriteConfirmation,
} from '$stores/undo.svelte';
import {
  createKeyboardFocusController,
  isEditableTextTarget,
  isKeyboardEventInEditableText,
  isNativeRedoShortcutEvent,
  isRepoUndoShortcutEvent,
} from '../../src/app/keyboard-focus-controller';
import { buildNativeMenuSyncPayload } from '../../src/app/native-menu-sync';
import {
  APP_SHELL_DELIVERED_ACTION_IDS,
  APP_SHELL_DELIVERED_WAVES,
  APP_SHELL_NATIVE_MENU_ACTION_IDS,
} from '../../src/app/shell-constants';
import { isToolbarActionAllowedByHost } from '../../src/components/toolbar/Toolbar.host';
import {
  collectUndoRelatedRefs,
  formatUndoConfirmButtonLabel,
  formatUndoCreatedAt,
  formatUndoTargetDisplay,
  getUndoActionKindLabel,
  getUndoExternalChangeKindLabel,
  getUndoScopeItemKindLabel,
  groupUndoScopeItems,
} from '../../src/components/working-copy/undoPreviewModel';

const TOKEN_1 = `${UNDO_REVALIDATION_TOKEN_PREFIX}${'1a2b3c4d'.repeat(8)}`;
const TOKEN_2 = `${UNDO_REVALIDATION_TOKEN_PREFIX}${'9f8e7d6c'.repeat(8)}`;
const TOKEN_BLOCKED = `${UNDO_REVALIDATION_TOKEN_PREFIX}${'00112233'.repeat(8)}`;

function createDeferred<T>() {
  let resolve!: (value: T | PromiseLike<T>) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

function makeEntry(overrides: Partial<UndoEntrySummary> = {}): UndoEntrySummary {
  return {
    entryId: 'undo-entry-1',
    repoId: 'repo-a',
    actionKind: 'Commit',
    summary: '提交「feat: 新增登录页」',
    createdAtMs: 1_730_000_100_000,
    affectedPaths: ['src/login.ts'],
    affectedRefs: ['HEAD', 'refs/heads/main'],
    ...overrides,
  };
}

function makeStateResponse(
  overrides: Partial<UndoStateResponse> = {},
): UndoStateResponse {
  const repoId = overrides.repoId ?? 'repo-a';
  return {
    repoId,
    canUndo: true,
    stackDepth: 2,
    maxStackDepth: 50,
    topEntry: makeEntry({ repoId }),
    lastSkippedReason: null,
    ...overrides,
  };
}

function makePreviewResponse(
  overrides: Partial<UndoPreviewResponse> = {},
): UndoPreviewResponse {
  const repoId = overrides.repoId ?? 'repo-a';
  return {
    repoId,
    entryId: 'undo-entry-1',
    actionKind: 'Commit',
    summary: '提交「feat: 新增登录页」',
    createdAtMs: 1_730_000_100_000,
    scopeItems: [
      {
        kind: 'Head',
        target: 'HEAD',
        currentValue: 'refs/heads/main -> 22222222',
        restoreTargetValue: 'refs/heads/main -> 11111111',
        description: '将 HEAD 与分支 refs/heads/main 恢复至提交前状态',
      },
      {
        kind: 'Index',
        target: 'index',
        currentValue: '2 条暂存项',
        restoreTargetValue: '2 条暂存项',
        description: '恢复提交前暂存区内容',
      },
    ],
    hasExternalChanges: false,
    externalChanges: [],
    canExecute: true,
    blockingReason: null,
    requiresOverwriteConfirmation: false,
    revalidationToken: TOKEN_1,
    observedStateVersion: 4,
    observedIndexVersion: 2,
    ...overrides,
  };
}

function makeSnapshot(overrides: Partial<RepoSnapshot> = {}): RepoSnapshot {
  return {
    repoId: 'repo-a',
    worktreePath: '/tmp/repo-a',
    gitDirPath: '/tmp/repo-a/.git',
    stateVersion: 5,
    indexVersion: 3,
    headKind: 'Normal',
    headBranch: 'main',
    headOid: '1'.repeat(40),
    operationKind: 'None',
    operationStep: null,
    operationTotal: null,
    conflictCount: 0,
    conflictedPaths: [],
    files: [],
    allowedActions: {
      hasStagedChanges: true,
      canCommit: true,
      canStage: false,
      canUnstage: true,
      canContinueOperation: false,
      canSkipOperation: false,
      canAbortOperation: false,
      canCreateBranchAtHead: true,
    },
    ...overrides,
  };
}

function makeExecuteResponse(
  overrides: Partial<ExecuteUndoResponse> = {},
): ExecuteUndoResponse {
  const repoId = overrides.snapshot?.repoId ?? 'repo-a';
  return {
    operationId: 'op-undo-test-1',
    undoneEntryId: 'undo-entry-1',
    actionKind: 'Commit',
    summary: '提交「feat: 新增登录页」',
    overwroteExternalChanges: false,
    snapshot: makeSnapshot({ repoId }),
    remainingUndoCount: 1,
    nextUndoEntry: makeEntry({
      repoId,
      entryId: 'undo-entry-0',
      actionKind: 'DeleteBranch',
      summary: '删除分支「feature/old」',
    }),
    ...overrides,
  };
}

interface FakeDomNode {
  tagName?: string;
  tag?: string;
  type?: string;
  readOnly?: boolean;
  disabled?: boolean;
  isContentEditable?: boolean;
  contentEditable?: string;
  attrs?: Record<string, string>;
  parentElement?: FakeDomNode | null;
  getAttribute?: (name: string) => string | null;
  closest?: (selector: string) => FakeDomNode | null;
}

function makeDomNode(init: Omit<FakeDomNode, 'getAttribute' | 'closest'>): FakeDomNode {
  const node: FakeDomNode = {
    ...init,
    getAttribute(name: string): string | null {
      return init.attrs?.[name] ?? null;
    },
    closest(selector: string): FakeDomNode | null {
      if (selector === '[data-focus-scope]') {
        let cur: FakeDomNode | null | undefined = node;
        while (cur) {
          if (cur.getAttribute?.('data-focus-scope') !== null) {
            return cur;
          }
          cur = cur.parentElement;
        }
      }
      return null;
    },
  };
  return node;
}

function makeKeyEvent(init: {
  key: string;
  code: string;
  metaKey?: boolean;
  ctrlKey?: boolean;
  shiftKey?: boolean;
  altKey?: boolean;
  repeat?: boolean;
  isComposing?: boolean;
  target?: unknown;
}): { event: KeyboardEvent; wasPrevented: () => boolean } {
  let prevented = false;
  const event = {
    key: init.key,
    code: init.code,
    metaKey: init.metaKey ?? false,
    ctrlKey: init.ctrlKey ?? false,
    shiftKey: init.shiftKey ?? false,
    altKey: init.altKey ?? false,
    repeat: init.repeat ?? false,
    isComposing: init.isComposing ?? false,
    target: (init.target ?? null) as EventTarget | null,
    get defaultPrevented() {
      return prevented;
    },
    preventDefault() {
      prevented = true;
    },
    stopPropagation() {},
  } as KeyboardEvent;
  return {
    event,
    wasPrevented: () => prevented,
  };
}

afterEach(() => {
  repoStore.reset();
  vi.restoreAllMocks();
});

describe('20C.3 undo.svelte.ts 状态机、跨仓隔离与并发竞态防护', () => {
  it('按 repoId 隔离撤销栈状态，支持切仓关闭旧预览、removeRepo 与 pruneRepos 清理', async () => {
    const executeSpy = vi.fn<
      (req: ExecuteUndoRequest) => Promise<ExecuteUndoResponse>
    >();
    const store = createUndoStore({
      transport: {
        getUndoState: async (req: UndoStateRequest) => {
          if (req.repoId === 'repo-a') {
            return makeStateResponse({
              repoId: 'repo-a',
              stackDepth: 3,
              topEntry: makeEntry({
                repoId: 'repo-a',
                entryId: 'entry-a-3',
                summary: '提交「A 仓提交」',
              }),
            });
          }
          return makeStateResponse({
            repoId: 'repo-b',
            canUndo: false,
            stackDepth: 0,
            topEntry: null,
            lastSkippedReason: '单文件超过备份上限',
          });
        },
        previewUndo: async (req: UndoPreviewRequest) =>
          makePreviewResponse({
            repoId: req.repoId,
            entryId: 'entry-a-3',
            summary: '提交「A 仓提交」',
          }),
        executeUndo: executeSpy,
      },
    });

    store.setActiveRepo('repo-a', { selectionGeneration: 1 });
    await store.refreshUndoState('repo-a');
    expect(store.canUndo).toBe(true);
    expect(store.depth).toBe(3);
    expect(store.topEntry?.entryId).toBe('entry-a-3');

    // 打开 A 仓预览，随后切到 B 仓 -> A 仓预览必须安全关闭且绝不调用 repoExecuteUndo
    const previewRes = await store.openUndoPreview();
    expect(previewRes.ok).toBe(true);
    expect(store.previewOpen).toBe(true);

    store.setActiveRepo('repo-b', { selectionGeneration: 2 });
    await store.refreshUndoState('repo-b');
    expect(store.activeRepoId).toBe('repo-b');
    expect(store.previewOpen).toBe(false);
    expect(store.canUndo).toBe(false);
    expect(store.depth).toBe(0);
    expect(store.lastSkippedReason).toBe('单文件超过备份上限');
    expect(store.getRepoState('repo-a').canUndo).toBe(true);
    expect(store.getRepoState('repo-a').previewOpen).toBe(false);
    expect(executeSpy).not.toHaveBeenCalled();

    // pruneRepos 裁剪掉已关闭的 repo-a，保留 repo-b
    store.pruneRepos(['repo-b']);
    expect(store.getRepoState('repo-a').canUndo).toBe(false);
    expect(store.getRepoState('repo-a').depth).toBe(0);
    expect(store.getRepoState('repo-b').lastSkippedReason).toBe('单文件超过备份上限');

    // removeRepo 移除活跃仓 repo-b
    store.removeRepo('repo-b');
    expect(store.activeRepoId).toBeNull();
    expect(store.canUndo).toBe(false);
  });

  it('严格丢弃晚于新请求返回、切仓后返回、取消预览后返回及关仓后返回的过期响应', async () => {
    const stateReq1 = createDeferred<UndoStateResponse>();
    const stateReq2 = createDeferred<UndoStateResponse>();
    let stateCallCount = 0;

    const previewReq1 = createDeferred<UndoPreviewResponse>();
    const previewReq2 = createDeferred<UndoPreviewResponse>();
    let previewCallCount = 0;

    const execReq = createDeferred<ExecuteUndoResponse>();
    const onExecutedSpy = vi.fn();

    const store = createUndoStore({
      onUndoExecuted: onExecutedSpy,
      transport: {
        getUndoState: () => {
          stateCallCount += 1;
          return stateCallCount === 1 ? stateReq1.promise : stateReq2.promise;
        },
        previewUndo: () => {
          previewCallCount += 1;
          return previewCallCount === 1
            ? previewReq1.promise
            : previewReq2.promise;
        },
        executeUndo: () => execReq.promise,
      },
    });

    // 1. 并发 refreshUndoState：req2 先落库，req1 晚到必须丢弃
    store.setActiveRepo('repo-a', { selectionGeneration: 1 });
    const p1 = store.refreshUndoState('repo-a');
    const p2 = store.refreshUndoState('repo-a');

    stateReq2.resolve(
      makeStateResponse({
        repoId: 'repo-a',
        stackDepth: 5,
        topEntry: makeEntry({ entryId: 'entry-latest', summary: '最新提交' }),
      }),
    );
    const r2 = await p2;
    expect(r2.ok).toBe(true);
    expect(store.depth).toBe(5);
    expect(store.topEntry?.entryId).toBe('entry-latest');

    stateReq1.resolve(
      makeStateResponse({
        repoId: 'repo-a',
        stackDepth: 1,
        topEntry: makeEntry({ entryId: 'entry-stale', summary: '过期旧提交' }),
      }),
    );
    const r1 = await p1;
    expect(r1.stale).toBe(true);
    expect(store.depth).toBe(5);
    expect(store.topEntry?.entryId).toBe('entry-latest');

    // 2. openUndoPreview 在途时用户取消关闭预览：晚到响应严禁重新弹开弹窗
    const pvPromise1 = store.openUndoPreview();
    expect(store.previewOpen).toBe(true);
    expect(store.previewLoading).toBe(true);
    expect(store.closeUndoPreview()).toBe(true);
    expect(store.previewOpen).toBe(false);

    previewReq1.resolve(makePreviewResponse({ entryId: 'stale-preview' }));
    const pvRes1 = await pvPromise1;
    expect(pvRes1.stale).toBe(true);
    expect(store.previewOpen).toBe(false);
    expect(store.preview).toBeNull();

    // 3. executeUndo 在途时切仓：晚到成功响应绝不回写到新仓，也不触发 onUndoExecuted
    const pvPromise2 = store.openUndoPreview();
    previewReq2.resolve(makePreviewResponse({ repoId: 'repo-a', entryId: 'entry-2' }));
    await pvPromise2;
    expect(store.canSubmit).toBe(true);

    const execPromise = store.executeUndo();
    expect(store.executing).toBe(true);
    // 执行中普通 closeUndoPreview 被锁定防误关
    expect(store.closeUndoPreview()).toBe(false);

    // 切换到 repo-b 作废旧仓在途执行
    store.setActiveRepo('repo-b', { selectionGeneration: 2 });
    execReq.resolve(makeExecuteResponse({ undoneEntryId: 'entry-2' }));
    const execRes = await execPromise;
    expect(execRes.stale).toBe(true);
    expect(store.activeRepoId).toBe('repo-b');
    expect(store.canUndo).toBe(false);
    expect(onExecutedSpy).not.toHaveBeenCalled();
  });

  it('严格区分硬阻断（canExecute=false）与需显式勾选覆盖的外部二次修改，取消零写入', async () => {
    const executedRequests: ExecuteUndoRequest[] = [];
    let currentPreview: UndoPreviewResponse = makePreviewResponse({
      canExecute: false,
      blockingReason: '仓库当前处于 Merge 冲突状态，禁止通用撤销。',
      requiresOverwriteConfirmation: false,
      hasExternalChanges: true,
      externalChanges: [
        {
          kind: 'RepoOperationActive',
          target: '仓库状态',
          expectedPostWriteValue: '无进行中操作',
          actualCurrentValue: 'Merging（冲突数 1）',
          description: '存在进行中的合并冲突',
        },
      ],
      revalidationToken: TOKEN_BLOCKED,
    });

    const store = createUndoStore({
      generateOperationId: () => 'op-undo-fixed-001',
      transport: {
        previewUndo: async () => currentPreview,
        executeUndo: async (req) => {
          executedRequests.push(req);
          return makeExecuteResponse({
            operationId: req.operationId,
            undoneEntryId: req.entryId,
            snapshot: makeSnapshot({ repoId: req.repoId }),
            overwroteExternalChanges: req.allowOverwriteExternalChanges === true,
          });
        },
      },
    });

    store.setActiveRepo('repo-a', { selectionGeneration: 1 });

    // A. 硬阻断态：绝不可提交，即使尝试勾选覆盖也无效
    await store.openUndoPreview();
    expect(store.preview?.canExecute).toBe(false);
    expect(store.requiresOverwriteConfirmation).toBe(false);
    expect(store.canSubmit).toBe(false);
    store.setOverwriteConfirmed(true);
    expect(store.overwriteConfirmed).toBe(false);
    const blockedRes = await store.executeUndo();
    expect(blockedRes.ok).toBe(false);
    expect(blockedRes.blockedReason).toContain('Merge 冲突');
    expect(executedRequests).toHaveLength(0);

    // 取消预览零写入
    expect(store.closeUndoPreview()).toBe(true);
    expect(executedRequests).toHaveLength(0);

    // B. 存在外部二次修改且允许覆盖确认：未勾选前禁止提交，勾选后传 allowOverwriteExternalChanges: true
    currentPreview = makePreviewResponse({
      entryId: 'undo-entry-ext',
      actionKind: 'FileDiscard',
      summary: '丢弃文件「src/app.ts」更改',
      canExecute: true,
      requiresOverwriteConfirmation: true,
      hasExternalChanges: true,
      externalChanges: [
        {
          kind: 'WorktreeFileModified',
          target: 'src/app.ts',
          expectedPostWriteValue: '96 字节',
          actualCurrentValue: '144 字节',
          description: '文件在丢弃后被外部编辑器再次修改',
        },
      ],
      revalidationToken: TOKEN_1,
      observedStateVersion: 7,
      observedIndexVersion: 3,
    });

    await store.openUndoPreview();
    expect(previewRequiresOverwriteConfirmation(store.preview)).toBe(true);
    expect(store.overwriteConfirmed).toBe(false);
    expect(store.canSubmit).toBe(false);

    const unconfirmedRes = await store.executeUndo();
    expect(unconfirmedRes.ok).toBe(false);
    expect(unconfirmedRes.blockedReason).toContain('勾选确认覆盖');
    expect(executedRequests).toHaveLength(0);

    store.setOverwriteConfirmed(true);
    expect(store.canSubmit).toBe(true);
    expect(canSubmitUndoPreview(store.activeState)).toBe(true);

    const confirmedRes = await store.executeUndo();
    expect(confirmedRes.ok).toBe(true);
    expect(executedRequests).toHaveLength(1);
    expect(executedRequests[0]).toEqual({
      repoId: 'repo-a',
      entryId: 'undo-entry-ext',
      revalidationToken: TOKEN_1,
      allowOverwriteExternalChanges: true,
      operationId: 'op-undo-fixed-001',
      expectedStateVersion: 7,
      expectedIndexVersion: 3,
    });
    expect(store.previewOpen).toBe(false);
    expect(store.depth).toBe(1);
    expect(store.topEntry?.entryId).toBe('undo-entry-0');
  });

  it('命中 StaleState 时保留预览打开、重置覆盖勾选、作废旧令牌并自动拉取最新预览', async () => {
    let previewRound = 0;
    const executedTokens: string[] = [];

    const store = createUndoStore({
      transport: {
        previewUndo: async () => {
          previewRound += 1;
          if (previewRound === 1) {
            return makePreviewResponse({
              entryId: 'undo-entry-stale',
              canExecute: true,
              requiresOverwriteConfirmation: true,
              hasExternalChanges: true,
              externalChanges: [
                {
                  kind: 'WorktreeFileModified',
                  target: 'src/a.ts',
                  description: '首次检出的外部修改',
                },
              ],
              revalidationToken: TOKEN_1,
              observedStateVersion: 8,
              observedIndexVersion: 4,
            });
          }
          return makePreviewResponse({
            entryId: 'undo-entry-stale',
            canExecute: true,
            requiresOverwriteConfirmation: true,
            hasExternalChanges: true,
            externalChanges: [
              {
                kind: 'WorktreeFileModified',
                target: 'src/a.ts',
                description: '最新重验检出的外部修改',
              },
            ],
            revalidationToken: TOKEN_2,
            observedStateVersion: 9,
            observedIndexVersion: 5,
          });
        },
        executeUndo: async (req) => {
          executedTokens.push(req.revalidationToken);
          if (req.revalidationToken === TOKEN_1) {
            const staleErr: CommandError = {
              code: 'StaleState',
              message: '预览重验令牌已过期，仓库状态已推进至 v9',
              retryable: true,
              details: { latestStateVersion: 9 },
              latestStateVersion: 9,
              latestIndexVersion: 5,
            };
            throw staleErr;
          }
          return makeExecuteResponse({
            operationId: req.operationId,
            undoneEntryId: req.entryId,
            snapshot: makeSnapshot({ repoId: req.repoId }),
            overwroteExternalChanges: true,
            remainingUndoCount: 0,
            nextUndoEntry: null,
          });
        },
      },
    });

    store.setActiveRepo('repo-a', { selectionGeneration: 1 });
    await store.openUndoPreview();
    expect(store.preview?.revalidationToken).toBe(TOKEN_1);

    store.setOverwriteConfirmed(true);
    const staleResult = await store.executeUndo();
    expect(staleResult.ok).toBe(false);
    expect(staleResult.staleStateReloaded).toBe(true);
    expect(staleResult.error?.code).toBe('StaleState');

    // 关键不变量：弹窗保持打开、覆盖勾选已重置为 false、展示中文提示、已自动拿到新令牌 TOKEN_2
    expect(store.previewOpen).toBe(true);
    expect(store.overwriteConfirmed).toBe(false);
    expect(store.canSubmit).toBe(false);
    expect(store.staleNotice).toContain('自动重新获取最新撤销预览');
    expect(store.preview?.revalidationToken).toBe(TOKEN_2);
    expect(store.preview?.observedStateVersion).toBe(9);
    expect(previewRound).toBe(2);

    // 重新勾选确认后再次执行，必须使用新令牌 TOKEN_2 而非旧令牌 TOKEN_1
    store.setOverwriteConfirmed(true);
    const retryResult = await store.executeUndo();
    expect(retryResult.ok).toBe(true);
    expect(executedTokens).toEqual([TOKEN_1, TOKEN_2]);
    expect(store.previewOpen).toBe(false);
    expect(store.canUndo).toBe(false);
    expect(store.depth).toBe(0);
  });

  it('常规可执行预览以 allowOverwriteExternalChanges=false 提交并生成合法 operationId', async () => {
    const receivedRequests: ExecuteUndoRequest[] = [];
    const onExecuted = vi.fn();

    const store = createUndoStore({
      onUndoExecuted: onExecuted,
      transport: {
        previewUndo: async () =>
          makePreviewResponse({
            canExecute: true,
            requiresOverwriteConfirmation: false,
            hasExternalChanges: false,
            externalChanges: [],
            observedStateVersion: 3,
            observedIndexVersion: 0,
          }),
        executeUndo: async (req) => {
          receivedRequests.push(req);
          return makeExecuteResponse({
            operationId: req.operationId,
            undoneEntryId: req.entryId,
            snapshot: makeSnapshot({ repoId: req.repoId }),
          });
        },
      },
    });

    const opIdSample = generateUndoOperationId();
    expect(opIdSample.startsWith('op-undo-')).toBe(true);
    expect(/\s/.test(opIdSample)).toBe(false);

    store.setActiveRepo('repo-a', { selectionGeneration: 1 });
    await store.openUndoPreview();
    expect(store.canSubmit).toBe(true);

    const res = await store.executeUndo();
    expect(res.ok).toBe(true);
    expect(receivedRequests).toHaveLength(1);
    expect(receivedRequests[0].allowOverwriteExternalChanges).toBe(false);
    expect(receivedRequests[0].expectedStateVersion).toBe(3);
    // observedIndexVersion 为 0 时安全省略，避免触发 MIN_EXPECTED_STATE_VERSION=1 校验拒绝
    expect(receivedRequests[0].expectedIndexVersion).toBeUndefined();
    expect(onExecuted).toHaveBeenCalledTimes(1);
  });

  it('W1B-R1-P1-01：写后恢复/部分恢复/回滚失败错误（即使错误码为 StaleState）优先作废旧预览并触发恢复回调，不走普通过期重拉', async () => {
    let previewCalls = 0;
    const recoveryEvents: Array<{
      repoId: string;
      partialRecovery: boolean;
      headRollbackFailed: boolean;
    }> = [];

    let nextExecError: CommandError = {
      code: 'StaleState',
      message: '撤销已落盘但写后重扫失败',
      retryable: true,
      details: {
        needsRecovery: true,
        rescanError: 'git status failed with exit 128',
      },
    };

    const store = createUndoStore({
      onRecoveryRequired: ({ repoId, inspection }) => {
        recoveryEvents.push({
          repoId,
          partialRecovery: inspection.partialRecovery,
          headRollbackFailed: inspection.headRollbackFailed,
        });
      },
      transport: {
        previewUndo: async () => {
          previewCalls += 1;
          return makePreviewResponse({
            repoId: 'repo-a',
            entryId: `undo-entry-rec-${previewCalls}`,
            requiresOverwriteConfirmation: true,
            hasExternalChanges: true,
            externalChanges: [
              {
                kind: 'WorktreeFileModified',
                target: 'src/a.ts',
                description: '文件存在外部改动',
              },
            ],
            revalidationToken: TOKEN_1,
            observedStateVersion: 10,
            observedIndexVersion: 3,
          });
        },
        executeUndo: async () => {
          throw nextExecError;
        },
      },
    });

    // 1. StaleState + details.needsRecovery=true：绝不触发自动重拉预览，立即关闭旧预览、清空 canUndo 并调用 onRecoveryRequired
    store.setActiveRepo('repo-a', { selectionGeneration: 1 });
    await store.openUndoPreview();
    store.setOverwriteConfirmed(true);
    expect(previewCalls).toBe(1);

    const res1 = await store.executeUndo();
    expect(res1.ok).toBe(false);
    expect(res1.needsRecovery).toBe(true);
    expect(res1.staleStateReloaded).toBeUndefined();
    expect(previewCalls).toBe(1);
    expect(store.previewOpen).toBe(false);
    expect(store.preview).toBeNull();
    expect(store.overwriteConfirmed).toBe(false);
    expect(store.canUndo).toBe(false);
    expect(store.depth).toBe(0);
    expect(recoveryEvents).toEqual([
      { repoId: 'repo-a', partialRecovery: false, headRollbackFailed: false },
    ]);

    // 2. partialRecovery=true + headRollbackFailed=true
    nextExecError = {
      code: 'GitCliFailed',
      message: 'HEAD 补偿回滚失败',
      retryable: false,
      details: {
        partialRecovery: true,
        headRollbackFailed: true,
        rollbackError: 'cannot lock ref HEAD',
      },
    };
    await store.openUndoPreview();
    store.setOverwriteConfirmed(true);
    const res2 = await store.executeUndo();
    expect(res2.ok).toBe(false);
    expect(res2.needsRecovery).toBe(true);
    expect(res2.partialRecovery).toBe(true);
    expect(res2.headRollbackFailed).toBe(true);
    expect(store.previewOpen).toBe(false);
    expect(store.canUndo).toBe(false);
    expect(recoveryEvents).toHaveLength(2);
    expect(recoveryEvents[1]).toEqual({
      repoId: 'repo-a',
      partialRecovery: true,
      headRollbackFailed: true,
    });

    // 3. partialRecovery=false（完整回滚）不误判为 needsRecovery
    const cleanRollback = inspectUndoExecutionRecovery({
      code: 'GitCliFailed',
      message: '已完整回滚',
      retryable: false,
      details: { headRolledBack: true, partialRecovery: false },
    });
    expect(cleanRollback.needsRecovery).toBe(false);
  });

  it('W1B-R1-P1-03：新版本快照作废旧预览与覆盖勾选并重拉（执行中跳过自身快照）；StaleState 二次预览失败时 staleStateReloaded=false 且不残留已刷新提示', async () => {
    let previewRound = 0;
    const preview2Deferred = createDeferred<UndoPreviewResponse>();
    const execDeferred = createDeferred<ExecuteUndoResponse>();
    let failNextPreview = false;

    const store = createUndoStore({
      transport: {
        previewUndo: async () => {
          previewRound += 1;
          if (failNextPreview) {
            const err: CommandError = {
              code: 'ExternalLock',
              message: '检测到外部 index.lock 占用',
              retryable: true,
              details: null,
            };
            throw err;
          }
          if (previewRound === 1) {
            return makePreviewResponse({
              repoId: 'repo-a',
              entryId: 'undo-entry-v10',
              requiresOverwriteConfirmation: true,
              hasExternalChanges: true,
              externalChanges: [
                {
                  kind: 'WorktreeFileModified',
                  target: 'src/app.ts',
                  description: 'v10 外部改动',
                },
              ],
              revalidationToken: TOKEN_1,
              observedStateVersion: 10,
              observedIndexVersion: 3,
            });
          }
          if (previewRound === 2) {
            return preview2Deferred.promise;
          }
          return makePreviewResponse({
            repoId: 'repo-a',
            entryId: 'undo-entry-v10',
            revalidationToken: TOKEN_2,
            observedStateVersion: 11,
            observedIndexVersion: 4,
          });
        },
        executeUndo: async () => execDeferred.promise,
      },
    });

    store.setActiveRepo('repo-a', { selectionGeneration: 1 });
    await store.openUndoPreview();
    store.setOverwriteConfirmed(true);
    expect(store.overwriteConfirmed).toBe(true);
    expect(store.preview?.observedStateVersion).toBe(10);

    // 1. 收到更新版本快照 v11：立即作废旧预览与覆盖确认勾选，并自动触发第 2 次预览
    const update1 = store.handleRepoSnapshotUpdated(
      makeSnapshot({ repoId: 'repo-a', stateVersion: 11, indexVersion: 4 }),
      { selectionGeneration: 1 },
    );
    expect(update1.invalidated).toBe(true);
    expect(update1.skippedWhileExecuting).toBe(false);
    expect(store.overwriteConfirmed).toBe(false);
    expect(store.preview).toBeNull();
    expect(store.previewLoading).toBe(true);
    expect(store.staleNotice).toBeNull();

    preview2Deferred.resolve(
      makePreviewResponse({
        repoId: 'repo-a',
        entryId: 'undo-entry-v10',
        requiresOverwriteConfirmation: true,
        hasExternalChanges: true,
        externalChanges: [
          {
            kind: 'WorktreeFileModified',
            target: 'src/app.ts',
            description: 'v11 最新外部改动',
          },
        ],
        revalidationToken: TOKEN_2,
        observedStateVersion: 11,
        observedIndexVersion: 4,
      }),
    );
    await new Promise((resolve) => setTimeout(resolve, 0));
    expect(store.previewLoading).toBe(false);
    expect(store.preview?.revalidationToken).toBe(TOKEN_2);
    expect(store.preview?.observedStateVersion).toBe(11);
    expect(store.overwriteConfirmed).toBe(false);
    expect(store.staleNotice).toContain('state v11');

    // 2. 执行期间收到执行自身广播的 v12 快照：跳过处理，不干扰在途执行请求；若随后命中 StaleState 且二次预览失败，staleStateReloaded=false 且清空 staleNotice
    store.setOverwriteConfirmed(true);
    const execPromise = store.executeUndo();
    expect(store.executing).toBe(true);

    const selfUpdate = store.handleRepoSnapshotUpdated(
      makeSnapshot({ repoId: 'repo-a', stateVersion: 12, indexVersion: 5 }),
      { selectionGeneration: 1 },
    );
    expect(selfUpdate.invalidated).toBe(false);
    expect(selfUpdate.skippedWhileExecuting).toBe(true);
    expect(previewRound).toBe(2);

    failNextPreview = true;
    const staleErr: CommandError = {
      code: 'StaleState',
      message: '令牌已过期',
      retryable: true,
      details: null,
    };
    execDeferred.reject(staleErr);
    const execRes = await execPromise;
    expect(execRes.ok).toBe(false);
    expect(execRes.staleStateReloaded).toBe(false);
    expect(store.previewOpen).toBe(true);
    expect(store.previewError?.code).toBe('ExternalLock');
    expect(store.staleNotice).toBeNull();
  });

  it('W1B-R1-P1-03 遗漏 A：首次预览在途推进版本及响应落地前版本核对均作废旧预览并重拉，且防止无限重拉循环', async () => {
    const preview1 = createDeferred<UndoPreviewResponse>();
    const preview2 = createDeferred<UndoPreviewResponse>();
    const executedRequests: ExecuteUndoRequest[] = [];
    let callIdx = 0;

    // 1. 首次预览在途（preview === null）收到 v11 广播：立即作废迟到 v10 响应并重拉 v11
    const store = createUndoStore({
      transport: {
        previewUndo: () => {
          callIdx += 1;
          return callIdx === 1 ? preview1.promise : preview2.promise;
        },
        executeUndo: async (req) => {
          executedRequests.push(req);
          return makeExecuteResponse({
            operationId: req.operationId,
            undoneEntryId: req.entryId,
            snapshot: makeSnapshot({
              repoId: req.repoId,
              stateVersion: req.expectedStateVersion + 1,
              indexVersion: (req.expectedIndexVersion ?? 4) + 1,
            }),
          });
        },
      },
    });

    store.setActiveRepo('repo-a', {
      selectionGeneration: 1,
      snapshot: makeSnapshot({ repoId: 'repo-a', stateVersion: 10, indexVersion: 3 }),
    });
    const firstOpenPromise = store.openUndoPreview();
    expect(store.previewLoading).toBe(true);
    expect(store.preview).toBeNull();

    const updateRes = store.handleRepoSnapshotUpdated(
      makeSnapshot({ repoId: 'repo-a', stateVersion: 11, indexVersion: 4 }),
      { selectionGeneration: 1 },
    );
    expect(updateRes.invalidated).toBe(true);
    expect(callIdx).toBe(2);

    // 释放迟到 v10 响应：必须严格丢弃，绝不落地展示
    preview1.resolve(
      makePreviewResponse({
        repoId: 'repo-a',
        requiresOverwriteConfirmation: true,
        hasExternalChanges: true,
        revalidationToken: TOKEN_1,
        observedStateVersion: 10,
        observedIndexVersion: 3,
      }),
    );
    expect((await firstOpenPromise).stale).toBe(true);
    expect(store.preview).toBeNull();
    expect(store.previewLoading).toBe(true);

    // 释放最新 v11 响应：正常展示并仅允许提交 v11 新令牌
    preview2.resolve(
      makePreviewResponse({
        repoId: 'repo-a',
        requiresOverwriteConfirmation: true,
        hasExternalChanges: true,
        revalidationToken: TOKEN_2,
        observedStateVersion: 11,
        observedIndexVersion: 4,
      }),
    );
    await new Promise((resolve) => setTimeout(resolve, 0));
    expect(store.preview?.observedStateVersion).toBe(11);
    expect(store.preview?.revalidationToken).toBe(TOKEN_2);
    expect(store.overwriteConfirmed).toBe(false);

    store.setOverwriteConfirmed(true);
    const execRes = await store.executeUndo();
    expect(execRes.ok).toBe(true);
    expect(executedRequests).toHaveLength(1);
    expect(executedRequests[0].expectedStateVersion).toBe(11);
    expect(executedRequests[0].revalidationToken).toBe(TOKEN_2);

    // 2. 响应落地前复核最新快照版本（未走 handleRepoSnapshotUpdated）：拒绝落后响应并有限次自动重拉，后端持续返回旧版本时终止循环
    let currentSnap = makeSnapshot({
      repoId: 'repo-loop',
      stateVersion: 10,
      indexVersion: 3,
    });
    const loopDeferred1 = createDeferred<UndoPreviewResponse>();
    let loopPreviewCalls = 0;
    const loopStore = createUndoStore({
      getCurrentRepoSnapshot: (repoId) =>
        currentSnap.repoId === repoId ? currentSnap : null,
      transport: {
        previewUndo: async () => {
          loopPreviewCalls += 1;
          if (loopPreviewCalls === 1) {
            return loopDeferred1.promise;
          }
          // 模拟后端异常持续返回落后 v10，验证绝不死循环且不展示旧预览
          return makePreviewResponse({
            repoId: 'repo-loop',
            revalidationToken: TOKEN_1,
            observedStateVersion: 10,
            observedIndexVersion: 3,
          });
        },
      },
    });
    loopStore.setActiveRepo('repo-loop', { selectionGeneration: 1 });
    const loopPromise = loopStore.openUndoPreview();
    currentSnap = makeSnapshot({
      repoId: 'repo-loop',
      stateVersion: 11,
      indexVersion: 4,
    });
    loopDeferred1.resolve(
      makePreviewResponse({
        repoId: 'repo-loop',
        revalidationToken: TOKEN_1,
        observedStateVersion: 10,
        observedIndexVersion: 3,
      }),
    );
    const loopRes = await loopPromise;
    expect(loopRes.ok).toBe(false);
    expect(loopRes.error?.code).toBe('StaleState');
    expect(loopPreviewCalls).toBe(2);
    expect(loopStore.preview).toBeNull();
    expect(loopStore.previewLoading).toBe(false);
    expect(loopStore.canSubmit).toBe(false);
  });

  it('W1B-R1-P1-03 遗漏 B：执行期间收到新快照后返回普通失败（IoError/ExternalLock）立即作废旧预览与覆盖授权并重拉，且隔离取消/切仓迟到响应', async () => {
    const exec1 = createDeferred<ExecuteUndoResponse>();
    const exec2 = createDeferred<ExecuteUndoResponse>();
    const reloadAfterIoErr = createDeferred<UndoPreviewResponse>();
    const reloadAfterLockErr = createDeferred<UndoPreviewResponse>();
    const executedRequests: ExecuteUndoRequest[] = [];
    let previewRound = 0;
    let execRound = 0;

    const store = createUndoStore({
      transport: {
        previewUndo: async () => {
          previewRound += 1;
          if (previewRound === 1) {
            return makePreviewResponse({
              repoId: 'repo-a',
              requiresOverwriteConfirmation: true,
              hasExternalChanges: true,
              revalidationToken: TOKEN_1,
              observedStateVersion: 10,
              observedIndexVersion: 3,
            });
          }
          if (previewRound === 2) {
            return reloadAfterIoErr.promise;
          }
          return reloadAfterLockErr.promise;
        },
        executeUndo: async (req) => {
          executedRequests.push(req);
          execRound += 1;
          if (execRound === 1) {
            return exec1.promise;
          }
          if (execRound === 2) {
            return exec2.promise;
          }
          return makeExecuteResponse({
            operationId: req.operationId,
            undoneEntryId: req.entryId,
            snapshot: makeSnapshot({
              repoId: req.repoId,
              stateVersion: req.expectedStateVersion + 1,
              indexVersion: (req.expectedIndexVersion ?? 3) + 1,
            }),
          });
        },
      },
    });

    store.setActiveRepo('repo-a', {
      selectionGeneration: 1,
      snapshot: makeSnapshot({ repoId: 'repo-a', stateVersion: 10, indexVersion: 3 }),
    });
    await store.openUndoPreview();
    store.setOverwriteConfirmed(true);
    expect(store.canSubmit).toBe(true);

    // 1. 执行在途期间收到同仓 v11 快照（保持 indexVersion 不变），随后返回普通 IoError（无恢复标记）
    const pExec1 = store.executeUndo();
    const duringExecSnap = store.handleRepoSnapshotUpdated(
      makeSnapshot({ repoId: 'repo-a', stateVersion: 11, indexVersion: 3 }),
      { selectionGeneration: 1 },
    );
    expect(duringExecSnap.invalidated).toBe(false);
    expect(duringExecSnap.skippedWhileExecuting).toBe(true);

    const ioErr: CommandError = {
      code: 'IoError',
      message: '写入目标文件临时失败',
      retryable: true,
      details: null,
    };
    exec1.reject(ioErr);
    await new Promise((resolve) => setTimeout(resolve, 0));

    // 旧预览与覆盖授权立即作废，确认按钮不可提交，同时保留普通失败提示并自动发起第 2 次预览
    expect(previewRound).toBe(2);
    expect(store.preview).toBeNull();
    expect(store.previewLoading).toBe(true);
    expect(store.overwriteConfirmed).toBe(false);
    expect(store.canSubmit).toBe(false);
    expect(store.executeError?.code).toBe('IoError');

    reloadAfterIoErr.resolve(
      makePreviewResponse({
        repoId: 'repo-a',
        requiresOverwriteConfirmation: true,
        hasExternalChanges: true,
        revalidationToken: TOKEN_2,
        observedStateVersion: 11,
        observedIndexVersion: 3,
      }),
    );
    const res1 = await pExec1;
    expect(res1.ok).toBe(false);
    expect(res1.error?.code).toBe('IoError');
    expect(res1.staleStateReloaded).toBe(true);
    expect(store.preview?.observedStateVersion).toBe(11);
    expect(store.preview?.revalidationToken).toBe(TOKEN_2);
    expect(store.overwriteConfirmed).toBe(false);
    expect(store.canSubmit).toBe(false);
    expect(store.executeError?.code).toBe('IoError');
    expect(store.staleNotice).toContain('state v11');

    // 2. 重新勾选后再次提交，绝不重复发送旧 v10 与 TOKEN_1；若此次在途收到 v12 后报 ExternalLock 且用户在重拉期间取消，迟到预览严格丢弃
    store.setOverwriteConfirmed(true);
    const pExec2 = store.executeUndo();
    expect(executedRequests).toHaveLength(2);
    expect(executedRequests[0].expectedStateVersion).toBe(10);
    expect(executedRequests[0].revalidationToken).toBe(TOKEN_1);
    expect(executedRequests[1].expectedStateVersion).toBe(11);
    expect(executedRequests[1].revalidationToken).toBe(TOKEN_2);

    store.handleRepoSnapshotUpdated(
      makeSnapshot({ repoId: 'repo-a', stateVersion: 12, indexVersion: 4 }),
      { selectionGeneration: 1 },
    );
    const lockErr: CommandError = {
      code: 'ExternalLock',
      message: '外部进程持有 index.lock',
      retryable: true,
      details: null,
    };
    exec2.reject(lockErr);
    await new Promise((resolve) => setTimeout(resolve, 0));
    expect(previewRound).toBe(3);
    expect(store.previewLoading).toBe(true);

    // 重拉期间取消预览，迟到响应不得回写或重新打开弹窗
    expect(store.closeUndoPreview()).toBe(true);
    reloadAfterLockErr.resolve(
      makePreviewResponse({
        repoId: 'repo-a',
        revalidationToken: TOKEN_2,
        observedStateVersion: 12,
        observedIndexVersion: 4,
      }),
    );
    const res2 = await pExec2;
    expect(res2.stale).toBe(true);
    expect(store.previewOpen).toBe(false);
    expect(store.preview).toBeNull();
  });

  it('W1B-R1-P2-03 & 关仓迟到响应：缺少可信状态版本阻断并刷新、响应归属不匹配拒绝回写、在途 removeRepo 彻底丢弃迟到响应', async () => {
    const executeSpy = vi.fn<(req: ExecuteUndoRequest) => Promise<ExecuteUndoResponse>>();
    const stateSpy = vi.fn<(req: UndoStateRequest) => Promise<UndoStateResponse>>();
    const onExecutedSpy = vi.fn();
    let previewSeq = 0;

    const store = createUndoStore({
      onUndoExecuted: onExecutedSpy,
      generateOperationId: () => 'op-undo-check-1',
      transport: {
        getUndoState: (req) => {
          stateSpy(req);
          return Promise.resolve(makeStateResponse({ repoId: req.repoId, stackDepth: 2 }));
        },
        previewUndo: async (req) => {
          previewSeq += 1;
          return makePreviewResponse({
            repoId: req.repoId,
            entryId: 'entry-target-1',
            observedStateVersion: previewSeq === 1 ? 0 : 12,
            observedIndexVersion: 0,
            revalidationToken: previewSeq === 1 ? TOKEN_1 : TOKEN_2,
          });
        },
        executeUndo: executeSpy,
      },
    });

    store.setActiveRepo('repo-a', { selectionGeneration: 1 });
    await store.refreshUndoState('repo-a');
    expect(store.depth).toBe(2);

    // 1. observedStateVersion=0 且无外部可信版本 -> 绝不回退 1 发送 IPC，直接阻断并自动刷新预览
    await store.openUndoPreview();
    const missingVerRes = await store.executeUndo();
    expect(missingVerRes.ok).toBe(false);
    expect(missingVerRes.staleStateReloaded).toBe(true);
    expect(executeSpy).not.toHaveBeenCalled();
    expect(store.preview?.observedStateVersion).toBe(12);
    expect(store.preview?.revalidationToken).toBe(TOKEN_2);

    // 2. 响应归属校验：operationId / undoneEntryId / snapshot.repoId 任一不匹配均拒绝回写且不调用 onUndoExecuted
    const mismatchCases: Array<Partial<ExecuteUndoResponse>> = [
      { operationId: 'op-wrong-id', undoneEntryId: 'entry-target-1', snapshot: makeSnapshot({ repoId: 'repo-a' }) },
      { operationId: 'op-undo-check-1', undoneEntryId: 'entry-wrong', snapshot: makeSnapshot({ repoId: 'repo-a' }) },
      { operationId: 'op-undo-check-1', undoneEntryId: 'entry-target-1', snapshot: makeSnapshot({ repoId: 'repo-other' }) },
    ];
    for (const badOverride of mismatchCases) {
      await store.openUndoPreview();
      executeSpy.mockResolvedValueOnce(
        makeExecuteResponse({
          remainingUndoCount: 0,
          nextUndoEntry: null,
          ...badOverride,
        }),
      );
      const mismatchRes = await store.executeUndo();
      expect(mismatchRes.ok).toBe(false);
      expect(mismatchRes.responseMismatch).toBe(true);
      expect(mismatchRes.error?.message).toContain('归属校验失败');
      expect(store.depth).toBe(2);
      expect(store.canUndo).toBe(true);
      expect(store.preview).toBeNull();
      expect(onExecutedSpy).not.toHaveBeenCalled();
    }

    // 3. 真实关仓（removeRepo）在途迟到响应：state / preview / execute 全部丢弃且不重建已关仓缓存
    const lateState = createDeferred<UndoStateResponse>();
    const latePreview = createDeferred<UndoPreviewResponse>();
    const lateExec = createDeferred<ExecuteUndoResponse>();
    const closeStore = createUndoStore({
      onUndoExecuted: onExecutedSpy,
      transport: {
        getUndoState: () => lateState.promise,
        previewUndo: () => latePreview.promise,
        executeUndo: () => lateExec.promise,
      },
    });
    closeStore.setActiveRepo('repo-close-1', { selectionGeneration: 1 });
    const pState = closeStore.refreshUndoState('repo-close-1');
    const pPreview = closeStore.openUndoPreview();
    closeStore.removeRepo('repo-close-1');
    lateState.resolve(makeStateResponse({ repoId: 'repo-close-1', stackDepth: 4 }));
    latePreview.resolve(makePreviewResponse({ repoId: 'repo-close-1' }));
    expect((await pState).stale).toBe(true);
    expect((await pPreview).stale).toBe(true);
    expect(closeStore.activeRepoId).toBeNull();
    expect(closeStore.getRepoState('repo-close-1').canUndo).toBe(false);
    expect(closeStore.getRepoState('repo-close-1').previewOpen).toBe(false);

    // 执行中关仓迟到响应同样彻底丢弃
    const closeExecStore = createUndoStore({
      onUndoExecuted: onExecutedSpy,
      transport: {
        previewUndo: async () =>
          makePreviewResponse({ repoId: 'repo-close-2', entryId: 'entry-c2' }),
        executeUndo: () => lateExec.promise,
      },
    });
    closeExecStore.setActiveRepo('repo-close-2', { selectionGeneration: 1 });
    await closeExecStore.openUndoPreview();
    const pExec = closeExecStore.executeUndo();
    closeExecStore.removeRepo('repo-close-2');
    lateExec.resolve(
      makeExecuteResponse({
        undoneEntryId: 'entry-c2',
        snapshot: makeSnapshot({ repoId: 'repo-close-2' }),
      }),
    );
    expect((await pExec).stale).toBe(true);
    expect(closeExecStore.getRepoState('repo-close-2').lastUndoResult).toBeNull();
    expect(onExecutedSpy).not.toHaveBeenCalled();
  });

  it('W1B-R1-P2-06：摘要查询失败后清除陈旧 canUndo 并进入 error 状态，区分加载中、失败与空栈', async () => {
    const stateDeferred1 = createDeferred<UndoStateResponse>();
    let callIdx = 0;
    const store = createUndoStore({
      transport: {
        getUndoState: async (req) => {
          callIdx += 1;
          if (callIdx === 1) {
            return stateDeferred1.promise;
          }
          if (callIdx === 2) {
            const err: CommandError = {
              code: 'IoError',
              message: '无法读取仓库撤销状态',
              retryable: true,
              details: null,
            };
            throw err;
          }
          return makeStateResponse({
            repoId: req.repoId,
            canUndo: false,
            stackDepth: 0,
            topEntry: null,
          });
        },
      },
    });

    store.setActiveRepo('repo-a', { selectionGeneration: 1 });
    expect(store.stateStatus).toBe('idle');

    // 1. 加载中态
    const p1 = store.refreshUndoState('repo-a');
    expect(store.loading).toBe(true);
    expect(store.stateStatus).toBe('loading');

    stateDeferred1.resolve(makeStateResponse({ repoId: 'repo-a', stackDepth: 2 }));
    await p1;
    expect(store.stateStatus).toBe('ready');
    expect(store.canUndo).toBe(true);
    expect(store.depth).toBe(2);

    // 2. 再次查询失败：必须清除陈旧 canUndo/depth/topEntry 并置 stateStatus='error'
    const failRes = await store.refreshUndoState('repo-a');
    expect(failRes.ok).toBe(false);
    expect(store.stateStatus).toBe('error');
    expect(store.stateError?.code).toBe('IoError');
    expect(store.canUndo).toBe(false);
    expect(store.depth).toBe(0);
    expect(store.topEntry).toBeNull();

    // 3. 重新查询返回空栈：进入 ready 态且 stateError=null
    const retryRes = await store.refreshUndoState('repo-a');
    expect(retryRes.ok).toBe(true);
    expect(store.stateStatus).toBe('ready');
    expect(store.stateError).toBeNull();
    expect(store.canUndo).toBe(false);
  });
});

describe('20C.3 严格文本焦点优先判定、键盘路由与原生菜单同步', () => {
  it('准确识别各类可编辑元素与非文本控件（input / textarea / contenteditable 及其祖先继承与 false 截断）', () => {
    const textInput = makeDomNode({ tagName: 'INPUT', type: 'text' });
    const searchInput = makeDomNode({ tagName: 'INPUT', type: 'search' });
    const readonlyInput = makeDomNode({
      tagName: 'INPUT',
      type: 'text',
      readOnly: true,
    });
    const disabledInput = makeDomNode({
      tagName: 'INPUT',
      type: 'text',
      disabled: true,
    });
    const checkboxInput = makeDomNode({ tagName: 'INPUT', type: 'checkbox' });
    const buttonInput = makeDomNode({ tagName: 'INPUT', type: 'button' });
    const textarea = makeDomNode({ tagName: 'TEXTAREA' });
    const readonlyTextarea = makeDomNode({ tagName: 'TEXTAREA', readOnly: true });

    const ceEmpty = makeDomNode({ tagName: 'DIV', attrs: { contenteditable: '' } });
    const ceTrueParent = makeDomNode({
      tagName: 'DIV',
      attrs: { contenteditable: 'true' },
    });
    const ceChild = makeDomNode({ tagName: 'SPAN', parentElement: ceTrueParent });
    const cePlaintext = makeDomNode({
      tagName: 'DIV',
      attrs: { contenteditable: 'plaintext-only' },
    });
    const ceFalseInner = makeDomNode({
      tagName: 'SPAN',
      attrs: { contenteditable: 'false' },
      parentElement: ceTrueParent,
    });
    const plainButton = makeDomNode({ tagName: 'BUTTON' });

    expect(isEditableTextTarget(textInput)).toBe(true);
    expect(isEditableTextTarget(searchInput)).toBe(true);
    expect(isEditableTextTarget(readonlyInput)).toBe(false);
    expect(isEditableTextTarget(disabledInput)).toBe(false);
    expect(isEditableTextTarget(checkboxInput)).toBe(false);
    expect(isEditableTextTarget(buttonInput)).toBe(false);
    expect(isEditableTextTarget(textarea)).toBe(true);
    expect(isEditableTextTarget(readonlyTextarea)).toBe(false);
    expect(isEditableTextTarget(ceEmpty)).toBe(true);
    expect(isEditableTextTarget(ceChild)).toBe(true);
    expect(isEditableTextTarget(cePlaintext)).toBe(true);
    expect(isEditableTextTarget(ceFalseInner)).toBe(false);
    expect(isEditableTextTarget(plainButton)).toBe(false);

    expect(
      isKeyboardEventInEditableText({ target: ceChild }, plainButton),
    ).toBe(true);
  });

  it('精准区分 macOS / Windows 的撤销与原生重做快捷键，绝不误拦截 edit.redo', () => {
    expect(
      isRepoUndoShortcutEvent({ key: 'z', code: 'KeyZ', metaKey: true }, 'macos'),
    ).toBe(true);
    expect(
      isRepoUndoShortcutEvent(
        { key: 'z', code: 'KeyZ', metaKey: true, shiftKey: true },
        'macos',
      ),
    ).toBe(false);
    expect(
      isNativeRedoShortcutEvent(
        { key: 'z', code: 'KeyZ', metaKey: true, shiftKey: true },
        'macos',
      ),
    ).toBe(true);

    expect(
      isRepoUndoShortcutEvent({ key: 'z', code: 'KeyZ', ctrlKey: true }, 'windows'),
    ).toBe(true);
    expect(
      isNativeRedoShortcutEvent({ key: 'y', code: 'KeyY', ctrlKey: true }, 'windows'),
    ).toBe(true);
    expect(
      isNativeRedoShortcutEvent(
        { key: 'z', code: 'KeyZ', ctrlKey: true, shiftKey: true },
        'windows',
      ),
    ).toBe(true);

    // W1B-R1-P2-02：Windows QWERTZ 布局优先依据有效 event.key 判断，key='z', code='KeyY' 绝不被误判成 Ctrl+Y
    expect(
      isRepoUndoShortcutEvent({ key: 'z', code: 'KeyY', ctrlKey: true }, 'windows'),
    ).toBe(true);
    expect(
      isNativeRedoShortcutEvent({ key: 'z', code: 'KeyY', ctrlKey: true }, 'windows'),
    ).toBe(false);
    expect(
      isNativeRedoShortcutEvent({ key: 'y', code: 'KeyZ', ctrlKey: true }, 'windows'),
    ).toBe(true);
    expect(
      isRepoUndoShortcutEvent({ key: 'y', code: 'KeyZ', ctrlKey: true }, 'windows'),
    ).toBe(false);
    // 仅在 event.key 不可用（Unidentified / 空 / 非 ASCII）时回退至 event.code
    expect(
      isRepoUndoShortcutEvent(
        { key: 'Unidentified', code: 'KeyZ', ctrlKey: true },
        'windows',
      ),
    ).toBe(true);
    expect(
      isRepoUndoShortcutEvent({ key: 'я', code: 'KeyZ', ctrlKey: true }, 'windows'),
    ).toBe(true);
    expect(
      isNativeRedoShortcutEvent({ key: '', code: 'KeyY', ctrlKey: true }, 'windows'),
    ).toBe(true);
  });

  it('KeyboardFocusController 在文本焦点下绝不拦截 Cmd/Ctrl+Z，非文本焦点才触发撤销预览且绝不拦截 Redo', () => {
    const gen = repoStore.selectRepo('repo-kb-1');
    repoStore.applySnapshot(makeSnapshot({ repoId: 'repo-kb-1', stateVersion: 1 }), {
      generation: gen,
    });

    const openUndoSpy = vi.fn();
    let currentPlatform: 'macos' | 'windows' = 'macos';
    let modalOpen = false;
    let canUndoNow = true;

    const focusStore = createFocusStore({
      actions: actionsStore,
      deliveredWaves: APP_SHELL_DELIVERED_WAVES,
    });

    const controller = createKeyboardFocusController({
      focusStore,
      isModalOpen: () => modalOpen,
      getKeyboardPlatform: () => currentPlatform,
      getActiveView: () => 'working_copy',
      getActiveToolbarController: () => null,
      getSelectedFileEntry: () => null,
      getAllowMessageOnlyAmendNow: () => false,
      getHasUpstream: () => false,
      getIsAnyOperationBusy: () => false,
      getCanFetchNow: () => false,
      getCanPullNow: () => false,
      getCanPushNow: () => false,
      getCanNewBranchNow: () => false,
      getCanCheckoutBranchNow: () => false,
      getCanCommitNow: () => false,
      getCanAiGenerateNow: () => false,
      getCanUndoNow: () => canUndoNow,
      openUndoPreview: openUndoSpy,
      getActivePullStrategy: () => 'merge',
      runSyncFetch: async () => undefined,
      runSyncPull: async () => undefined,
      runSyncPush: async () => undefined,
      openCloneDialogFromAction: () => {},
      switchToWorkingCopyView: () => {},
      switchToBookmarksView: () => {},
      switchToHistoryView: () => {},
      openNewBranchDialog: () => {},
      openCheckoutBranchDialog: () => {},
      handleToggleAmendAction: async () => {},
      handleCommitAction: async () => {},
    });

    // 1. 文本输入框内按 Cmd+Z / Ctrl+Z：不 preventDefault，不触发仓库撤销
    for (const editableTarget of [
      makeDomNode({ tagName: 'INPUT', type: 'text' }),
      makeDomNode({ tagName: 'TEXTAREA' }),
      makeDomNode({ tagName: 'DIV', attrs: { contenteditable: 'true' } }),
    ]) {
      currentPlatform = 'macos';
      const macEv = makeKeyEvent({
        key: 'z',
        code: 'KeyZ',
        metaKey: true,
        target: editableTarget,
      });
      controller.handleGlobalKeyDown(macEv.event);
      expect(macEv.wasPrevented()).toBe(false);

      currentPlatform = 'windows';
      const winEv = makeKeyEvent({
        key: 'z',
        code: 'KeyZ',
        ctrlKey: true,
        target: editableTarget,
      });
      controller.handleGlobalKeyDown(winEv.event);
      expect(winEv.wasPrevented()).toBe(false);
    }
    expect(openUndoSpy).not.toHaveBeenCalled();

    // 2. 非文本焦点按 Cmd+Shift+Z / Ctrl+Y：绝不拦截原生重做，绝不触发仓库撤销
    const fileListDiv = makeDomNode({
      tagName: 'DIV',
      attrs: { 'data-focus-scope': 'file_list' },
    });
    currentPlatform = 'macos';
    const macRedo = makeKeyEvent({
      key: 'z',
      code: 'KeyZ',
      metaKey: true,
      shiftKey: true,
      target: fileListDiv,
    });
    controller.handleGlobalKeyDown(macRedo.event);
    expect(macRedo.wasPrevented()).toBe(false);

    currentPlatform = 'windows';
    const winRedo = makeKeyEvent({
      key: 'y',
      code: 'KeyY',
      ctrlKey: true,
      target: fileListDiv,
    });
    controller.handleGlobalKeyDown(winRedo.event);
    expect(winRedo.wasPrevented()).toBe(false);
    expect(openUndoSpy).not.toHaveBeenCalled();

    // 3. 非文本焦点且 canUndoNow=true：macOS Cmd+Z 与 Windows Ctrl+Z 正常触发撤销预览
    currentPlatform = 'macos';
    const macUndo = makeKeyEvent({
      key: 'z',
      code: 'KeyZ',
      metaKey: true,
      target: fileListDiv,
    });
    controller.handleGlobalKeyDown(macUndo.event);
    expect(macUndo.wasPrevented()).toBe(true);
    expect(openUndoSpy).toHaveBeenCalledTimes(1);

    currentPlatform = 'windows';
    const winUndo = makeKeyEvent({
      key: 'z',
      code: 'KeyZ',
      ctrlKey: true,
      target: fileListDiv,
    });
    controller.handleGlobalKeyDown(winUndo.event);
    expect(winUndo.wasPrevented()).toBe(true);
    expect(openUndoSpy).toHaveBeenCalledTimes(2);

    // W1B-R1-P2-02：Windows QWERTZ 布局按下 Ctrl+Z（key='z', code='KeyY'）正确触发撤销预览；Ctrl+Y（key='y', code='KeyZ'）不拦截
    const qwertzUndo = makeKeyEvent({
      key: 'z',
      code: 'KeyY',
      ctrlKey: true,
      target: fileListDiv,
    });
    controller.handleGlobalKeyDown(qwertzUndo.event);
    expect(qwertzUndo.wasPrevented()).toBe(true);
    expect(openUndoSpy).toHaveBeenCalledTimes(3);

    const qwertzRedo = makeKeyEvent({
      key: 'y',
      code: 'KeyZ',
      ctrlKey: true,
      target: fileListDiv,
    });
    controller.handleGlobalKeyDown(qwertzRedo.event);
    expect(qwertzRedo.wasPrevented()).toBe(false);
    expect(openUndoSpy).toHaveBeenCalledTimes(3);

    // 4. 模态打开或无可撤销项时不再触发，且不调用 preventDefault
    modalOpen = true;
    const modalUndo = makeKeyEvent({
      key: 'z',
      code: 'KeyZ',
      ctrlKey: true,
      target: fileListDiv,
    });
    controller.handleGlobalKeyDown(modalUndo.event);
    expect(modalUndo.wasPrevented()).toBe(false);
    expect(openUndoSpy).toHaveBeenCalledTimes(3);

    modalOpen = false;
    canUndoNow = false;
    const emptyUndo = makeKeyEvent({
      key: 'z',
      code: 'KeyZ',
      ctrlKey: true,
      target: fileListDiv,
    });
    controller.handleGlobalKeyDown(emptyUndo.event);
    expect(emptyUndo.wasPrevented()).toBe(false);
    expect(openUndoSpy).toHaveBeenCalledTimes(3);
  });

  it('原生菜单清单精确放行 edit.undo 且排除 edit.redo，并同步焦点、忙碌、模态与可撤销状态', () => {
    expect(APP_SHELL_DELIVERED_ACTION_IDS.has('edit.undo')).toBe(true);
    expect(APP_SHELL_DELIVERED_ACTION_IDS.has('edit.redo')).toBe(false);
    expect(APP_SHELL_NATIVE_MENU_ACTION_IDS).toContain('edit.undo');
    expect(APP_SHELL_NATIVE_MENU_ACTION_IDS).not.toContain('edit.redo');

    const snap = makeSnapshot({ repoId: 'repo-menu' });
    const buildMenu = (overrides: {
      isTextInputFocused?: boolean;
      canUndoNow?: boolean;
      isModalOpen?: boolean;
      isBusy?: boolean;
    }) => {
      const built = buildNativeMenuSyncPayload({
        actionIds: APP_SHELL_NATIVE_MENU_ACTION_IDS,
        snapshot: snap,
        repoId: snap.repoId,
        selectionEpoch: 2,
        windowLabel: 'main',
        focusScope: overrides.isTextInputFocused ? 'composer' : 'working_copy',
        isTextInputFocused: overrides.isTextInputFocused ?? false,
        isBusy: overrides.isBusy ?? false,
        allowMessageOnlyAmend: false,
        hasSelection: false,
        hasStagedChanges: false,
        hasUnstagedChanges: false,
        hasActiveOperation: false,
        hasUpstream: false,
        activeView: 'working_copy',
        diffViewMode: 'unified',
        ignoreWhitespace: false,
        sidebarVisible: true,
        amendActive: false,
        canAmendCurrentRepo: false,
        amendBaselineLoading: false,
        canCommitNow: false,
        canAiGenerateNow: false,
        canFetchNow: false,
        canPullNow: false,
        canPushNow: false,
        canNewBranchNow: true,
        canCheckoutBranchNow: true,
        canUndoNow: overrides.canUndoNow ?? true,
        isModalOpen: overrides.isModalOpen ?? false,
        isCheckedFallback: () => false,
      });
      const parsed = JSON.parse(built.serialized) as {
        items: Array<{ id: string; enabled: boolean }>;
      };
      return parsed.items.find((item) => item.id === 'edit.undo');
    };

    expect(buildMenu({ canUndoNow: true, isTextInputFocused: false })?.enabled).toBe(
      true,
    );
    expect(buildMenu({ canUndoNow: false, isTextInputFocused: false })?.enabled).toBe(
      false,
    );
    expect(buildMenu({ canUndoNow: true, isTextInputFocused: true })?.enabled).toBe(
      false,
    );
    expect(buildMenu({ canUndoNow: true, isModalOpen: true })?.enabled).toBe(false);
    expect(buildMenu({ canUndoNow: true, isBusy: true })?.enabled).toBe(false);

    // W1B-R1-P0-01：模态打开期间同步禁用会创建新模态框或切换上下文的原生菜单动作，并由宿主守卫二次拦截
    const modalPayload = JSON.parse(
      buildNativeMenuSyncPayload({
        actionIds: APP_SHELL_NATIVE_MENU_ACTION_IDS,
        snapshot: snap,
        repoId: snap.repoId,
        selectionEpoch: 2,
        windowLabel: 'main',
        focusScope: 'working_copy',
        isTextInputFocused: false,
        isBusy: false,
        allowMessageOnlyAmend: false,
        hasSelection: false,
        hasStagedChanges: false,
        hasUnstagedChanges: false,
        hasActiveOperation: false,
        hasUpstream: false,
        activeView: 'working_copy',
        diffViewMode: 'unified',
        ignoreWhitespace: false,
        sidebarVisible: true,
        amendActive: false,
        canAmendCurrentRepo: false,
        amendBaselineLoading: false,
        canCommitNow: false,
        canAiGenerateNow: false,
        canFetchNow: false,
        canPullNow: false,
        canPushNow: false,
        canNewBranchNow: true,
        canCheckoutBranchNow: true,
        canUndoNow: true,
        isUndoPreviewOpen: true,
        isModalOpen: true,
        isCheckedFallback: () => false,
      }).serialized,
    ) as { items: Array<{ id: string; enabled: boolean }> };

    for (const blockedId of [
      'repo.open_quickly',
      'file.clone_repo',
      'file.open_repo',
      'app.settings',
      'window.bookmarks',
      'view.history',
    ]) {
      expect(modalPayload.items.find((i) => i.id === blockedId)?.enabled).toBe(
        false,
      );
      expect(
        isToolbarActionAllowedByHost(blockedId, {
          snapshot: snap,
          isUndoPreviewOpen: true,
          isModalOpen: true,
        }),
      ).toBe(false);
    }
    expect(modalPayload.items.find((i) => i.id === 'repo.refresh')?.enabled).toBe(
      true,
    );
  });
});

describe('20C.3 undoPreviewModel 展示标签、范围分组与格式化', () => {
  it('覆盖全部操作类型、影响范围分类顺序、外部二改标签、时间与关联引用提取', () => {
    for (const kind of UNDO_ACTION_KINDS) {
      expect(getUndoActionKindLabel(kind).length).toBeGreaterThan(0);
    }
    for (const scopeKind of UNDO_SCOPE_ITEM_KINDS) {
      expect(getUndoScopeItemKindLabel(scopeKind).length).toBeGreaterThan(0);
    }
    for (const extKind of UNDO_EXTERNAL_CHANGE_KINDS) {
      expect(getUndoExternalChangeKindLabel(extKind).length).toBeGreaterThan(0);
    }

    const groups = groupUndoScopeItems([
      { kind: 'Stash', target: 'stash@{0}', description: '恢复贮藏' },
      { kind: 'WorktreeFile', target: 'src/a.ts', description: '恢复文件' },
      { kind: 'Index', target: 'index', description: '恢复暂存区' },
      { kind: 'Head', target: 'HEAD', description: '恢复 HEAD' },
      { kind: 'BranchRef', target: 'refs/heads/main', description: '恢复分支' },
    ]);
    expect(groups.map((g) => g.key)).toEqual(['refs', 'index', 'worktree', 'stash']);
    expect(groups[0].items).toHaveLength(2);

    expect(formatUndoCreatedAt(0)).toBe('未知时间');
    expect(formatUndoCreatedAt(1_730_000_100_000)).toMatch(
      /^\d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2}$/,
    );

    const preview = makePreviewResponse();
    const entry = makeEntry({ affectedRefs: ['HEAD', 'refs/heads/feature/undo'] });
    expect(collectUndoRelatedRefs(preview, entry, 'main')).toEqual([
      'HEAD',
      'refs/heads/feature/undo',
    ]);

    // W1B-R1-P1-05：纯工作区文件恢复引用列表为空时绝不自动补入当前分支
    const worktreeOnlyPreview = makePreviewResponse({
      actionKind: 'FileDiscard',
      scopeItems: [
        {
          kind: 'WorktreeFile',
          target: 'README.md',
          description: '恢复工作区文件 README.md',
        },
      ],
    });
    const worktreeOnlyEntry = makeEntry({
      actionKind: 'FileDiscard',
      affectedRefs: [],
      affectedPaths: ['README.md'],
    });
    expect(collectUndoRelatedRefs(worktreeOnlyPreview, worktreeOnlyEntry, 'main')).toEqual(
      [],
    );

    // W1B-R1-P2-05：保留连续空白并对换行、回车、制表符、反斜杠等做可辨识无歧义转义
    expect(formatUndoTargetDisplay('src/app.ts')).toBe('src/app.ts');
    expect(formatUndoTargetDisplay('src/a  b.txt')).toBe('src/a  b.txt');
    expect(formatUndoTargetDisplay('src/a  b.txt')).not.toBe(
      formatUndoTargetDisplay('src/a b.txt'),
    );
    expect(formatUndoTargetDisplay('  lead.txt ')).toBe('  lead.txt ');
    expect(formatUndoTargetDisplay('src/a\nb\tc\rd.txt')).toBe(
      'src/a\\nb\\tc\\rd.txt',
    );
    expect(formatUndoTargetDisplay('src/a\\nb.txt')).toBe('src/a\\\\nb.txt');
    expect(formatUndoTargetDisplay('src/a\nb.txt')).not.toBe(
      formatUndoTargetDisplay('src/a\\nb.txt'),
    );

    expect(
      formatUndoConfirmButtonLabel({
        executing: true,
        preview,
        requiresOverwriteConfirmation: false,
      }),
    ).toBe('正在执行撤销…');
    expect(
      formatUndoConfirmButtonLabel({
        executing: false,
        preview: makePreviewResponse({ canExecute: false }),
        requiresOverwriteConfirmation: false,
      }),
    ).toBe('无法执行撤销');
    expect(
      formatUndoConfirmButtonLabel({
        executing: false,
        preview,
        requiresOverwriteConfirmation: true,
      }),
    ).toBe('确认覆盖并撤销');
    expect(
      formatUndoConfirmButtonLabel({
        executing: false,
        preview,
        requiresOverwriteConfirmation: false,
      }),
    ).toBe('确认撤销');
  });
});
