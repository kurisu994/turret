// M1.2 Wave 3B（12B.4）Stash 前端 UI、Store 编排、预览切换、Drop 二次确认与恢复锁原子配对单测
import { afterEach, describe, expect, it, vi } from 'vitest';
import { render } from 'svelte/server';
import {
  IPC_COMMANDS,
  setIpcTransportAdapter,
  type CommandError,
  type IpcTransportAdapter,
  type RepoSnapshot,
  type StashApplyRequest,
  type StashDetailRequest,
  type StashDetailResponse,
  type StashDropRequest,
  type StashEntry,
  type StashFileEntry,
  type StashListResponse,
  type StashMutationResponse,
  type StashPopRequest,
  type StashSaveRequest,
  type StashSaveResponse,
} from '$lib/ipc';
import { repoStore } from '$stores/repo.svelte';
import { createRepoOperationState } from '../../src/app/repo-operation-state.svelte';
import {
  buildStashApplyBackupWarningMessage,
  buildStashPopDropWarningMessage,
  createStashOperations,
  type StashMutationExecutionResult,
} from '../../src/app/stash-operations';
import type { ShellNoticeInput } from '../../src/app/branch-operation-feedback';
import { createStashViewController } from '../../src/components/stash-view/stash-controller';
import {
  evaluateStashPreviewSourceOptions,
  formatStashDisplayMessage,
  formatStashTruncatedReasons,
  getStashFileRowKey,
  parseStashDiffPreviewLines,
  validateStashSaveMessageInput,
} from '../../src/components/stash-view/stash-model';
import { createActivityController } from '../../src/components/toolbar/Activity.controller';
import StashDetails from '../../src/components/stash-view/StashDetails.svelte';
import StashDropConfirmDialog from '../../src/components/stash-view/StashDropConfirmDialog.svelte';
import StashList from '../../src/components/stash-view/StashList.svelte';
import {
  compileClientSvelteComponent,
  createInMemorySvelteRenderer,
  flushMicrotasks,
  flushSync,
  mount,
  unmount,
} from '../ui/a-shared';

const OID_STASH_0 = 'a'.repeat(40);
const OID_STASH_1 = 'b'.repeat(40);
const OID_BASE = 'c'.repeat(40);

function createDeferred<T>() {
  let resolve!: (value: T | PromiseLike<T>) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

function makeSnapshot(overrides: Partial<RepoSnapshot> = {}): RepoSnapshot {
  return {
    repoId: 'repo-stash-a',
    worktreePath: '/tmp/repo-stash-a',
    gitDirPath: '/tmp/repo-stash-a/.git',
    stateVersion: 5,
    indexVersion: 2,
    headKind: 'Normal',
    headBranch: 'main',
    headOid: OID_BASE,
    operationKind: 'None',
    operationStep: null,
    operationTotal: null,
    conflictCount: 0,
    conflictedPaths: [],
    files: [
      {
        repoPath: 'src/app.ts',
        displayPath: 'src/app.ts',
        indexStatus: 'Modified',
        worktreeStatus: 'Modified',
        isConflicted: false,
        oldPath: null,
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
    ...overrides,
  };
}

function makeStashEntry(overrides: Partial<StashEntry> = {}): StashEntry {
  return {
    stashOid: OID_STASH_0,
    index: 0,
    refName: 'stash@{0}',
    branchName: 'feature/stash-ui',
    message: '暂存首页样式重构',
    timestampMs: 1_710_000_000_000,
    baseCommitOid: OID_BASE,
    hasUntracked: true,
    hasIndexChanges: true,
    fileCount: 2,
    ...overrides,
  };
}

function makeStashDetail(overrides: Partial<StashDetailResponse> = {}): StashDetailResponse {
  const entry = overrides.entry ?? makeStashEntry();
  const files: StashFileEntry[] = overrides.files ?? [
    {
      repoPath: 'src/app.ts',
      displayPath: 'src/app.ts',
      status: 'Modified',
      oldPath: null,
      source: 'Worktree',
      isUntracked: false,
      isIndexOnly: false,
      additions: 4,
      deletions: 1,
    },
    {
      repoPath: 'src/app.ts',
      displayPath: 'src/app.ts',
      status: 'Modified',
      oldPath: null,
      source: 'IndexOnly',
      isUntracked: false,
      isIndexOnly: true,
      additions: 2,
      deletions: 0,
    },
    {
      repoPath: 'notes/todo.txt',
      displayPath: 'notes/todo.txt',
      status: 'Untracked',
      oldPath: null,
      source: 'Untracked',
      isUntracked: true,
      isIndexOnly: false,
      additions: 3,
      deletions: 0,
    },
  ];
  return {
    repoId: 'repo-stash-a',
    stateVersion: 5,
    entry,
    files,
    preview: {
      repoPath: 'src/app.ts',
      displayPath: 'src/app.ts',
      source: 'Worktree',
      isUntracked: false,
      isIndexOnly: false,
      isBinary: false,
      truncated: false,
      truncatedReasons: [],
      diffText: '@@ -1,2 +1,3 @@\n const a = 1;\n+const b = 2;\n',
      totalLines: 3,
    },
    ...overrides,
  };
}

function makeRealTestActivityController() {
  const controller = createActivityController();
  return {
    controller,
    getFailedTasks: () =>
      controller.getState().tasks.filter((t) => t.status === 'failed'),
    getConflictTasks: () =>
      controller.getState().tasks.filter((t) => t.status === 'conflict'),
  };
}

afterEach(() => {
  setIpcTransportAdapter(null);
  repoStore.reset();
  vi.restoreAllMocks();
});

describe('12B.4 Stash 纯模型与预览来源解析', () => {
  it('按 repoPath::source 唯一区分同路径的 Worktree 与 IndexOnly 条目并支持互切', () => {
    const detail = makeStashDetail();
    expect(getStashFileRowKey(detail.files[0])).toBe('src/app.ts::Worktree');
    expect(getStashFileRowKey(detail.files[1])).toBe('src/app.ts::IndexOnly');
    expect(getStashFileRowKey(detail.files[0])).not.toBe(
      getStashFileRowKey(detail.files[1]),
    );

    const cap = evaluateStashPreviewSourceOptions(detail, 'src/app.ts', 'Worktree');
    expect(cap.canToggleWorktreeAndIndexOnly).toBe(true);
    expect(cap.hasWorktreeForCurrentPath).toBe(true);
    expect(cap.hasIndexOnlyForCurrentPath).toBe(true);
    expect(cap.activeSource).toBe('Worktree');

    expect(formatStashTruncatedReasons(['MaxLines', 'MaxLineChars'])).toContain(
      '超长单行',
    );
    expect(parseStashDiffPreviewLines(detail.preview)).toHaveLength(3);
    expect(formatStashDisplayMessage(makeStashEntry({ message: '   ' }))).toBe(
      '(无备注)',
    );
  });

  it('校验 Save Stash 备注输入拦截换行、控制字符与超长备注', () => {
    expect(validateStashSaveMessageInput('').valid).toBe(true);
    expect(validateStashSaveMessageInput('重构表单校验').valid).toBe(true);
    expect(validateStashSaveMessageInput('line1\nline2').valid).toBe(false);
    expect(validateStashSaveMessageInput('a'.repeat(4097)).valid).toBe(false);
  });
});

describe('12B.4 Stash 视图控制器：Worktree/IndexOnly 切换、过期丢弃与跨仓防污染', () => {
  it('加载列表、自动拉取首条详情并支持 Worktree 与 IndexOnly 预览来源切换', async () => {
    const detailCalls: StashDetailRequest[] = [];
    const entry = makeStashEntry();
    const ctrl = createStashViewController({
      listFetcher: async () => ({
        repoId: 'repo-stash-a',
        stateVersion: 5,
        stashes: [entry],
      }),
      detailFetcher: async (req) => {
        detailCalls.push(req);
        const source = req.previewSource ?? 'Worktree';
        return makeStashDetail({
          preview: {
            repoPath: 'src/app.ts',
            displayPath: 'src/app.ts',
            source,
            isUntracked: false,
            isIndexOnly: source === 'IndexOnly',
            isBinary: false,
            truncated: false,
            truncatedReasons: [],
            diffText:
              source === 'IndexOnly'
                ? '@@ -1 +1 @@\n+index-only-change\n'
                : '@@ -1 +1 @@\n+worktree-change\n',
            totalLines: 2,
          },
        });
      },
    });

    await ctrl.setContext('repo-stash-a', 1, { autoLoad: true });
    expect(ctrl.getState().entries).toHaveLength(1);
    expect(ctrl.getState().selectedStashOid).toBe(OID_STASH_0);
    expect(ctrl.getState().selectedPreviewSource).toBe('Worktree');
    expect(ctrl.getState().detail?.preview?.diffText).toContain('worktree-change');

    // 切换为 IndexOnly 来源预览
    await ctrl.switchPreviewSource('IndexOnly');
    expect(ctrl.getState().selectedPreviewSource).toBe('IndexOnly');
    expect(ctrl.getState().detail?.preview?.diffText).toContain('index-only-change');
    expect(detailCalls[detailCalls.length - 1]?.previewSource).toBe('IndexOnly');

    ctrl.dispose();
  });

  it('连续切换 Stash 时后发先至不覆盖新选详情，且切仓/关仓后严格丢弃旧仓迟到响应', async () => {
    const listRepoA = createDeferred<StashListResponse>();
    const detailStash0 = createDeferred<StashDetailResponse>();
    const detailStash1 = createDeferred<StashDetailResponse>();

    const entry0 = makeStashEntry({ stashOid: OID_STASH_0, refName: 'stash@{0}' });
    const entry1 = makeStashEntry({
      stashOid: OID_STASH_1,
      index: 1,
      refName: 'stash@{1}',
      message: '第二条贮藏',
    });

    const ctrl = createStashViewController({
      listFetcher: async (req) => {
        if (req.repoId === 'repo-a') {
          return await listRepoA.promise;
        }
        return {
          repoId: req.repoId,
          stateVersion: 1,
          stashes: [],
        };
      },
      detailFetcher: async (req) => {
        if (req.expectedStashOid === OID_STASH_0) {
          return await detailStash0.promise;
        }
        return await detailStash1.promise;
      },
    });

    // 1. 先切到 repo-a（挂起列表请求），未返回前立即切到 repo-b
    const pendingRepoA = ctrl.setContext('repo-a', 1, { autoLoad: true });
    await ctrl.setContext('repo-b', 2, { autoLoad: true });

    // 旧 repo-a 列表结果迟到，必须被丢弃
    listRepoA.resolve({
      repoId: 'repo-a',
      stateVersion: 5,
      stashes: [entry0, entry1],
    });
    await pendingRepoA;

    expect(ctrl.getState().repoId).toBe('repo-b');
    expect(ctrl.getState().entries).toHaveLength(0);
    expect(ctrl.getState().droppedStaleListCount).toBeGreaterThanOrEqual(1);

    // 2. 切回 repo-a（代次 3）并在详情请求并发时测试序列号过期丢弃
    const ctrl2 = createStashViewController({
      listFetcher: async () => ({
        repoId: 'repo-a',
        stateVersion: 5,
        stashes: [entry0, entry1],
      }),
      detailFetcher: async (req) =>
        req.expectedStashOid === OID_STASH_0
          ? await detailStash0.promise
          : await detailStash1.promise,
    });

    const pInit = ctrl2.setContext('repo-a', 3, { autoLoad: true });
    await flushMicrotasks(4);
    const pSelect1 = ctrl2.selectStash(OID_STASH_1);
    detailStash1.resolve(makeStashDetail({ repoId: 'repo-a', entry: entry1 }));
    await pSelect1;
    expect(ctrl2.getState().detail?.entry.stashOid).toBe(OID_STASH_1);

    // 先前 stash0 详情晚回，必须被丢弃绝不覆盖 stash1
    detailStash0.resolve(makeStashDetail({ repoId: 'repo-a', entry: entry0 }));
    await pInit;
    expect(ctrl2.getState().detail?.entry.stashOid).toBe(OID_STASH_1);
    expect(ctrl2.getState().droppedStaleDetailCount).toBeGreaterThanOrEqual(1);

    // 3. 关仓（repoId = null）立即清空全部状态
    await ctrl2.setContext(null, 4, { autoLoad: true });
    expect(ctrl2.getState().entries).toHaveLength(0);
    expect(ctrl2.getState().detail).toBeNull();
    expect(ctrl2.getState().selectedStashOid).toBeNull();

    ctrl.dispose();
    ctrl2.dispose();
  });
});

describe('12B.4 Stash 组件渲染与交互：Pop dropError 告警、Drop 二次确认、大 Diff 截断提示与 Save 弹窗', () => {
  it('StashList 与 StashDetails SSR 正确呈现 selector、分支、文件数、Worktree/IndexOnly 切换与截断中文提示', () => {
    const entry = makeStashEntry();
    const listRendered = render(StashList, {
      props: {
        repoId: 'repo-stash-a',
        entries: [entry],
        selectedStashOid: entry.stashOid,
        onSelectStash: () => {},
        onRefresh: () => {},
      },
    });
    expect(listRendered.body).toContain('stash@{0}');
    expect(listRendered.body).toContain('暂存首页样式重构');
    expect(listRendered.body).toContain('feature/stash-ui');
    expect(listRendered.body).toContain('2 个文件');

    const truncatedDetail = makeStashDetail({
      preview: {
        repoPath: 'src/app.ts',
        displayPath: 'src/app.ts',
        source: 'Worktree',
        isUntracked: false,
        isIndexOnly: false,
        isBinary: false,
        truncated: true,
        truncatedReasons: ['MaxLines', 'MaxBytes'],
        diffText: '@@ -1 +1 @@\n+line\n',
        totalLines: 12000,
      },
    });
    const detailRendered = render(StashDetails, {
      props: {
        repoId: 'repo-stash-a',
        selectedEntry: entry,
        detail: truncatedDetail,
        selectedPreviewPath: 'src/app.ts',
        selectedPreviewSource: 'Worktree',
        onSelectPreviewFile: () => {},
        onSwitchPreviewSource: () => {},
      },
    });
    expect(detailRendered.body).toContain('stash-preview-source-worktree');
    expect(detailRendered.body).toContain('stash-preview-source-index-only');
    expect(detailRendered.body).toContain('独有暂存 (IndexOnly)');
    expect(detailRendered.body).toContain('超出最大预览行数阈值');
  });

  it('StashDetails 交互：Drop 必须经二次确认（取消零调用、确认带 confirmDrop: true），Pop 返回 dropError 展示显眼告警', async () => {
    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const ClientStashDetails = await compileClientSvelteComponent(
      'src/components/stash-view/StashDetails.svelte',
      host.renderer,
    );
    const root = host.createHostRoot();
    const entry = makeStashEntry();
    const detail = makeStashDetail();
    const dropCalls: Array<{ expectedStashOid: string; confirmDrop: boolean }> = [];
    const popCalls: Array<{ expectedStashOid: string; restoreIndex?: boolean }> = [];

    const mounted = mount(ClientStashDetails, {
      target: root,
      renderer: host.renderer,
      props: {
        repoId: 'repo-stash-a',
        selectedEntry: entry,
        detail,
        selectedPreviewPath: 'src/app.ts',
        selectedPreviewSource: 'Worktree',
        onPopStash: async (input: { expectedStashOid: string; restoreIndex?: boolean }) => {
          popCalls.push(input);
          return {
            kind: 'pop' as const,
            response: {
              operationId: 'op-pop-1',
              targetStashOid: OID_STASH_0,
              snapshot: makeSnapshot({ stateVersion: 6 }),
              hasConflicts: false,
              stashPreserved: true,
              stashDropped: false,
              dropStatus: 'Preserved' as const,
              preservationUncertain: false,
              dropError: {
                code: 'ExternalLock' as const,
                message: 'refs/stash.lock 已存在',
                retryable: true,
                details: null,
              },
            },
            snapshotApplied: true,
            hasConflicts: false,
            hasDropWarning: true,
            dropWarningMessage:
              'Stash 已应用到工作区，但自动删除失败 [ExternalLock]：refs/stash.lock 已存在。原 Stash（stash@{0}）仍保留在列表中，未被删除。',
          };
        },
        onDropStash: async (input: { expectedStashOid: string; confirmDrop: boolean }) => {
          dropCalls.push(input);
          return {
            kind: 'drop' as const,
            response: {
              operationId: 'op-drop-1',
              targetStashOid: OID_STASH_0,
              snapshot: makeSnapshot({ stateVersion: 7 }),
              hasConflicts: false,
              stashPreserved: false,
              stashDropped: true,
              dropStatus: 'Dropped' as const,
              preservationUncertain: false,
              dropError: null,
            },
            snapshotApplied: true,
            hasConflicts: false,
            hasDropWarning: false,
            dropWarningMessage: null,
          };
        },
      },
    });

    try {
      await flushMicrotasks(6);
      flushSync();

      // 1. 勾选 restoreIndex 并点击 Pop -> 出现显眼 dropError 告警横幅
      const restoreCheckbox = host.findByTestId(root, 'stash-restore-index-checkbox')!;
      restoreCheckbox.setAttribute('checked', 'true');
      host.dispatchEvent(restoreCheckbox, 'change', {
        currentTarget: { checked: true },
        target: { checked: true },
      });
      await flushMicrotasks(4);
      flushSync();

      host.dispatchEvent(host.findByTestId(root, 'stash-pop-btn')!, 'click');
      await flushMicrotasks(8);
      flushSync();

      expect(popCalls).toHaveLength(1);
      expect(popCalls[0]?.restoreIndex).toBe(true);
      const dropWarnBanner = host.findByTestId(root, 'stash-pop-drop-error-banner');
      expect(dropWarnBanner).not.toBeNull();
      expect(host.getTextContent(dropWarnBanner!)).toContain('自动删除失败');
      expect(host.getTextContent(dropWarnBanner!)).toContain('仍保留在列表中');

      // 2. 点击 Drop 按钮 -> 仅打开二次确认框，绝不直接调 onDropStash
      host.dispatchEvent(host.findByTestId(root, 'stash-drop-btn')!, 'click');
      await flushMicrotasks(4);
      flushSync();

      expect(dropCalls).toHaveLength(0);
      const dropDialog = host.findByTestId(root, 'stash-drop-dialog');
      expect(dropDialog).not.toBeNull();
      expect(host.getTextContent(dropDialog!)).toContain('stash@{0}');

      // 点击取消 -> 零调用
      host.dispatchEvent(host.findByTestId(root, 'stash-drop-cancel-btn')!, 'click');
      await flushMicrotasks(4);
      flushSync();
      expect(host.findByTestId(root, 'stash-drop-dialog')).toBeNull();
      expect(dropCalls).toHaveLength(0);

      // 再次点击 Drop -> 确认删除 -> 带 confirmDrop: true 调用
      host.dispatchEvent(host.findByTestId(root, 'stash-drop-btn')!, 'click');
      await flushMicrotasks(4);
      flushSync();
      host.dispatchEvent(host.findByTestId(root, 'stash-drop-confirm-btn')!, 'click');
      await flushMicrotasks(8);
      flushSync();

      expect(dropCalls).toHaveLength(1);
      expect(dropCalls[0]).toMatchObject({
        expectedStashOid: OID_STASH_0,
        confirmDrop: true,
      });
    } finally {
      await unmount(mounted);
      restoreGlobals();
    }
  });

  it('StashDropConfirmDialog SSR 清晰展示目标 selector 与摘要', () => {
    const rendered = render(StashDropConfirmDialog, {
      props: {
        entry: makeStashEntry(),
        onCancel: () => {},
        onConfirm: () => {},
      },
    });
    expect(rendered.body).toContain('确认删除 Stash');
    expect(rendered.body).toContain('stash@{0}');
    expect(rendered.body).toContain('暂存首页样式重构');
  });

  it('Stash Save 对话框正确透传 message / includeUntracked / keepIndex 并在无改动错误时展示清晰提示', async () => {
    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const ClientStashSave = await compileClientSvelteComponent(
      'src/components/toolbar/Stash.svelte',
      host.renderer,
    );
    const root = host.createHostRoot();
    const saveCalls: Array<{
      repoId?: string;
      message?: string | null;
      includeUntracked?: boolean;
      keepIndex?: boolean;
    }> = [];
    let closedCount = 0;

    const mounted = mount(ClientStashSave, {
      target: root,
      renderer: host.renderer,
      props: {
        open: true,
        snapshot: makeSnapshot(),
        onClose: () => {
          closedCount += 1;
        },
        onSaveStash: async (input: {
          repoId?: string;
          message?: string | null;
          includeUntracked?: boolean;
          keepIndex?: boolean;
        }) => {
          saveCalls.push(input);
          if (saveCalls.length === 1) {
            const noChangesErr: CommandError = {
              code: 'InvalidInput',
              message: '当前工作区没有可贮藏的改动',
              retryable: false,
              details: null,
            };
            throw noChangesErr;
          }
        },
      },
    });

    try {
      await flushMicrotasks(4);
      flushSync();

      const msgInput = host.findByTestId(root, 'stash-save-message-input')!;
      host.dispatchEvent(msgInput, 'input', {
        currentTarget: { value: '修复头部导航' },
        target: { value: '修复头部导航' },
      });
      host.dispatchEvent(host.findByTestId(root, 'stash-save-include-untracked')!, 'change', {
        currentTarget: { checked: true },
        target: { checked: true },
      });
      host.dispatchEvent(host.findByTestId(root, 'stash-save-keep-index')!, 'change', {
        currentTarget: { checked: true },
        target: { checked: true },
      });
      await flushMicrotasks(4);
      flushSync();

      // 第一次提交模拟无改动报错 -> 弹窗保持打开并展示错误提示
      host.dispatchEvent(host.findByTestId(root, 'stash-save-form')!, 'submit');
      await flushMicrotasks(6);
      flushSync();

      expect(saveCalls).toHaveLength(1);
      expect(saveCalls[0]).toEqual({
        repoId: 'repo-stash-a',
        message: '修复头部导航',
        includeUntracked: true,
        keepIndex: true,
      });
      expect(closedCount).toBe(0);
      const errBanner = host.findByTestId(root, 'stash-save-error');
      expect(errBanner).not.toBeNull();
      expect(host.getTextContent(errBanner!)).toContain('没有可贮藏的改动');

      // 第二次提交成功 -> 关闭对话框
      host.dispatchEvent(host.findByTestId(root, 'stash-save-form')!, 'submit');
      await flushMicrotasks(6);
      flushSync();
      expect(saveCalls).toHaveLength(2);
      expect(closedCount).toBe(1);
    } finally {
      await unmount(mounted);
      restoreGlobals();
    }
  });
});

describe('12B.4 Stash 写操作编排与 Wave 2B 恢复锁原子配对', () => {
  it('Pop dropError 绝不误报成功；Drop 拒绝 confirmDrop !== true；写后不确定触发恢复锁且仅合法手动刷新解锁', async () => {
    const snap = makeSnapshot();
    const gen = repoStore.selectRepo(snap.repoId);
    expect(repoStore.applySnapshot(snap, { generation: gen })).toBe(true);

    const repoOpState = createRepoOperationState();
    const activity = makeRealTestActivityController();
    const notices: ShellNoticeInput[] = [];
    let stashRefreshBumps = 0;
    let switchedToWc = 0;

    let saveMode: 'uncertain_error' | 'ok' = 'uncertain_error';
    const adapter: IpcTransportAdapter = {
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        if (command === IPC_COMMANDS.REPO_STASH_SAVE) {
          const req = args?.request as StashSaveRequest;
          expect(req.repoId).toBe(snap.repoId);
          if (saveMode === 'uncertain_error') {
            const uncertainErr: CommandError = {
              code: 'GitCliFailed',
              message: '写后状态重扫失败，无法确认工作区状态',
              retryable: true,
              details: { writeOutcomeUncertain: true, refreshFailed: true },
            };
            throw uncertainErr;
          }
          const resp: StashSaveResponse = {
            operationId: req.operationId,
            snapshot: makeSnapshot({ stateVersion: 6 }),
            createdEntry: makeStashEntry(),
            identityUncertain: false,
          };
          return resp as T;
        }
        if (command === IPC_COMMANDS.REPO_STASH_POP) {
          const req = args?.request as StashPopRequest;
          const resp: StashMutationResponse = {
            operationId: req.operationId,
            targetStashOid: req.expectedStashOid,
            snapshot: makeSnapshot({ stateVersion: 7 }),
            hasConflicts: false,
            stashPreserved: true,
            stashDropped: false,
            dropStatus: 'Preserved',
            preservationUncertain: false,
            dropError: {
              code: 'ExternalLock',
              message: '无法删除 refs/stash（锁冲突）',
              retryable: true,
              details: null,
            },
          };
          return resp as T;
        }
        if (command === IPC_COMMANDS.REPO_STASH_APPLY) {
          const req = args?.request as StashApplyRequest;
          const resp: StashMutationResponse = {
            operationId: req.operationId,
            targetStashOid: req.expectedStashOid,
            snapshot: makeSnapshot({
              stateVersion: 8,
              conflictCount: 1,
              conflictedPaths: ['src/app.ts'],
            }),
            hasConflicts: true,
            stashPreserved: true,
            stashDropped: false,
            dropStatus: 'NotRequested',
            preservationUncertain: false,
            dropError: null,
          };
          return resp as T;
        }
        if (command === IPC_COMMANDS.REPO_STASH_DROP) {
          const req = args?.request as StashDropRequest;
          const resp: StashMutationResponse = {
            operationId: req.operationId,
            targetStashOid: req.expectedStashOid,
            snapshot: makeSnapshot({ stateVersion: 9 }),
            hasConflicts: false,
            stashPreserved: false,
            stashDropped: true,
            dropStatus: 'Dropped',
            preservationUncertain: false,
            dropError: null,
          };
          return resp as T;
        }
        throw new Error(`Unexpected command: ${command}`);
      },
    };
    setIpcTransportAdapter(adapter);

    const stashOps = createStashOperations({
      activityController: activity.controller,
      repoOperationState: repoOpState,
      invokeCancelBackendOperation: async () => {},
      isSameActiveRepoSession: (id, g) =>
        repoStore.activeRepoId === id && repoStore.selectionGeneration === g,
      rescanRepoSnapshot: async () => makeSnapshot({ stateVersion: 6 }),
      syncStoresAfterSnapshotApplied: () => {},
      bumpStashRefreshSeq: () => {
        stashRefreshBumps += 1;
      },
      bumpHistoryRefreshSeq: () => {},
      switchToWorkingCopyView: () => {
        switchedToWc += 1;
      },
      setNotice: (n) => {
        notices.push(n);
      },
    });

    // 1. 未经确认的 dropStash 直接被拦截（零 IPC）
    await expect(
      stashOps.dropStash({
        expectedStashOid: OID_STASH_0,
        confirmDrop: false,
      }),
    ).rejects.toMatchObject({ code: 'InvalidInput' });

    // 2. Save Stash 返回 writeOutcomeUncertain -> 触发 Wave 2B 恢复锁
    await expect(stashOps.saveStash({ message: '测试不确定' })).rejects.toMatchObject({
      code: 'GitCliFailed',
    });
    expect(repoOpState.isRepoNeedsRecovery(snap.repoId, gen)).toBe(true);
    const lockSeqAfterFail = repoOpState.getWorkingCopyRecoveryLockSeq(snap.repoId, gen);
    expect(lockSeqAfterFail).toBeGreaterThan(0);

    // 3. 恢复锁生效期间，任何 Stash 写入口均被阻断
    saveMode = 'ok';
    await expect(stashOps.saveStash({ message: '锁内重试' })).rejects.toMatchObject({
      code: 'StaleState',
    });

    // 4. 过期自动补偿刷新（minLockSeq 落后于建锁序号）绝不能提前解锁
    repoOpState.recordRepoRefreshAccepted(snap.repoId, gen, {
      minLockSeq: lockSeqAfterFail - 1,
      minRefreshAttemptSeq: 0,
    });
    expect(repoOpState.isRepoNeedsRecovery(snap.repoId, gen)).toBe(true);

    // 5. 合法手动刷新（beginRepoRefreshAttempt + 精确匹配 refreshAttemptSeq 与 lockSeq）原子解锁
    const attemptSeq = repoOpState.beginRepoRefreshAttempt(snap.repoId, gen);
    // 模拟早于 attemptSeq 的过期回调到达 -> 仍不可解锁
    repoOpState.recordRepoRefreshAccepted(snap.repoId, gen, {
      minLockSeq: lockSeqAfterFail,
      minRefreshAttemptSeq: attemptSeq - 1,
    });
    expect(repoOpState.isRepoNeedsRecovery(snap.repoId, gen)).toBe(true);

    // 合法最新手动刷新接纳 -> 原子解锁
    repoOpState.recordRepoRefreshAccepted(snap.repoId, gen, {
      minLockSeq: lockSeqAfterFail,
      minRefreshAttemptSeq: attemptSeq,
    });
    expect(repoOpState.isRepoNeedsRecovery(snap.repoId, gen)).toBe(false);

    // 6. 解锁后 Pop 返回 dropError -> 明确 hasDropWarning=true 且发 warning 通知而非 success
    const popRes = await stashOps.popStash({
      expectedStashOid: OID_STASH_0,
      refName: 'stash@{0}',
      restoreIndex: true,
    });
    expect(popRes.hasDropWarning).toBe(true);
    expect(popRes.dropWarningMessage).toContain('自动删除失败');
    expect(popRes.dropWarningMessage).toContain('仍保留在列表中');
    const lastNotice = notices[notices.length - 1];
    expect(typeof lastNotice === 'object' && lastNotice?.level).toBe('warning');
    expect(activity.getFailedTasks().length).toBeGreaterThanOrEqual(2);

    // 7. Apply 返回冲突 -> 切换 Working Copy 并标记冲突任务
    const applyRes = await stashOps.applyStash({
      expectedStashOid: OID_STASH_0,
      refName: 'stash@{0}',
    });
    expect(applyRes.hasConflicts).toBe(true);
    expect(switchedToWc).toBe(1);
    expect(activity.getConflictTasks()).toHaveLength(1);
    expect(stashRefreshBumps).toBeGreaterThanOrEqual(2);

    // 8. 确认后的 Drop 正常完成
    const dropRes = await stashOps.dropStash({
      expectedStashOid: OID_STASH_0,
      refName: 'stash@{0}',
      confirmDrop: true,
    });
    expect(dropRes.response.stashDropped).toBe(true);

    // 9. buildStashPopDropWarningMessage 处理 preservationUncertain
    const uncertainMsg = buildStashPopDropWarningMessage(
      {
        operationId: 'op-u',
        targetStashOid: OID_STASH_0,
        snapshot: snap,
        hasConflicts: false,
        stashPreserved: false,
        stashDropped: false,
        dropStatus: 'Uncertain',
        preservationUncertain: true,
        dropError: null,
      },
      'stash@{0}',
      (e) => e,
    );
    expect(uncertainMsg).toContain('自动删除结果不确定');
  });
});

describe('12B.4 Round 2 回归：P1-01 选中与详情对齐、P1-06 冲突备份不确定、P1-07 写后诊断、P1-08 会话隔离、P1-09/P1-10 Drop 恢复锁与卸载清理', () => {
  it('W3B-R1-P1-01：切换 Stash A->B 期间立即清空旧详情并禁用写操作，B 加载失败与列表变空均绝不误操作 A', async () => {
    const entryA = makeStashEntry({
      stashOid: OID_STASH_0,
      index: 0,
      refName: 'stash@{0}',
      message: '条目 A',
    });
    const entryB = makeStashEntry({
      stashOid: OID_STASH_1,
      index: 1,
      refName: 'stash@{1}',
      message: '条目 B',
    });
    const detailBDeferred = createDeferred<StashDetailResponse>();
    const listDeferred2 = createDeferred<StashListResponse>();
    let listCallCount = 0;

    const ctrl = createStashViewController({
      listFetcher: async () => {
        listCallCount += 1;
        if (listCallCount === 1) {
          return {
            repoId: 'repo-stash-a',
            stateVersion: 5,
            stashes: [entryA, entryB],
          };
        }
        return await listDeferred2.promise;
      },
      detailFetcher: async (req) => {
        if (req.expectedStashOid === OID_STASH_0) {
          return makeStashDetail({ entry: entryA });
        }
        return await detailBDeferred.promise;
      },
    });

    await ctrl.setContext('repo-stash-a', 1, { autoLoad: true });
    expect(ctrl.getState().detail?.entry.stashOid).toBe(OID_STASH_0);

    // 1. 切换选中 B（B 详情挂起）：必须立即清除 A 的旧 detail，loadingDetail 为 true
    const selectBPromise = ctrl.selectStash(OID_STASH_1);
    expect(ctrl.getState().selectedStashOid).toBe(OID_STASH_1);
    expect(ctrl.getState().detail).toBeNull();
    expect(ctrl.getState().loadingDetail).toBe(true);

    // 2. 在组件层即使外部误传入错位的 A 详情或加载中/加载错误，StashDetails 写按钮一律禁用且点击零调用
    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const ClientStashDetails = await compileClientSvelteComponent(
      'src/components/stash-view/StashDetails.svelte',
      host.renderer,
    );
    const root = host.createHostRoot();
    const popCalls: Array<{ expectedStashOid: string }> = [];
    const applyCalls: Array<{ expectedStashOid: string }> = [];
    const dropCalls: Array<{ expectedStashOid: string }> = [];
    const detailA = makeStashDetail({ entry: entryA });

    const mountedLoading = mount(ClientStashDetails, {
      target: root,
      renderer: host.renderer,
      props: {
        repoId: 'repo-stash-a',
        selectionGeneration: 1,
        selectedEntry: entryB,
        detail: detailA,
        loading: true,
        error: null,
        onSelectPreviewFile: () => {},
        onSwitchPreviewSource: () => {},
        onApplyStash: async (input: { expectedStashOid: string }) => {
          applyCalls.push(input);
        },
        onPopStash: async (input: { expectedStashOid: string }) => {
          popCalls.push(input);
        },
        onDropStash: async (input: { expectedStashOid: string }) => {
          dropCalls.push(input);
        },
      },
    });
    try {
      await flushMicrotasks(4);
      flushSync();
      // 展示的必须是选中项 B，绝不显示旧 A
      expect(host.getTextContent(host.findByTestId(root, 'stash-detail-selector')!)).toContain('stash@{1}');
      expect(host.findByTestId(root, 'stash-pop-btn')!.getAttribute('disabled')).not.toBeNull();
      expect(host.findByTestId(root, 'stash-apply-btn')!.getAttribute('disabled')).not.toBeNull();
      expect(host.findByTestId(root, 'stash-drop-btn')!.getAttribute('disabled')).not.toBeNull();

      host.dispatchEvent(host.findByTestId(root, 'stash-pop-btn')!, 'click');
      host.dispatchEvent(host.findByTestId(root, 'stash-apply-btn')!, 'click');
      host.dispatchEvent(host.findByTestId(root, 'stash-drop-btn')!, 'click');
      await flushMicrotasks(4);
      expect(popCalls).toHaveLength(0);
      expect(applyCalls).toHaveLength(0);
      expect(dropCalls).toHaveLength(0);
    } finally {
      await unmount(mountedLoading);
    }

    // 3. B 详情加载失败：detail 仍保持 null 且 detailError 非空
    detailBDeferred.reject({
      code: 'IoError',
      message: '读取 B 详情失败',
      retryable: true,
      details: null,
    });
    await selectBPromise;
    expect(ctrl.getState().detail).toBeNull();
    expect(ctrl.getState().detailError?.code).toBe('IoError');

    const rootErr = host.createHostRoot();
    const mountedErr = mount(ClientStashDetails, {
      target: rootErr,
      renderer: host.renderer,
      props: {
        repoId: 'repo-stash-a',
        selectionGeneration: 1,
        selectedEntry: entryB,
        detail: makeStashDetail({ entry: entryB }),
        loading: false,
        error: {
          code: 'IoError',
          message: '读取 B 详情失败',
          retryable: true,
          details: null,
        },
        onSelectPreviewFile: () => {},
        onSwitchPreviewSource: () => {},
        onPopStash: async (input: { expectedStashOid: string }) => {
          popCalls.push(input);
        },
      },
    });
    try {
      await flushMicrotasks(4);
      flushSync();
      expect(host.findByTestId(rootErr, 'stash-pop-btn')!.getAttribute('disabled')).not.toBeNull();
      host.dispatchEvent(host.findByTestId(rootErr, 'stash-pop-btn')!, 'click');
      await flushMicrotasks(4);
      expect(popCalls).toHaveLength(0);
    } finally {
      await unmount(mountedErr);
      restoreGlobals();
    }

    // 4. 列表变空时同步作废挂起中的详情请求，迟到回包被丢弃
    const detailBDeferred2 = createDeferred<StashDetailResponse>();
    const ctrlEmpty = createStashViewController({
      listFetcher: async () => ({
        repoId: 'repo-stash-a',
        stateVersion: 6,
        stashes: [],
      }),
      detailFetcher: async () => await detailBDeferred2.promise,
    });
    await ctrlEmpty.setContext('repo-stash-a', 2, { autoLoad: false });
    const inFlightDetail = ctrlEmpty.selectStash(OID_STASH_1);
    await ctrlEmpty.refreshList();
    expect(ctrlEmpty.getState().selectedStashOid).toBeNull();
    expect(ctrlEmpty.getState().activeDetailRequestId).toBeNull();
    expect(ctrlEmpty.getState().loadingDetail).toBe(false);

    detailBDeferred2.resolve(makeStashDetail({ entry: entryB }));
    await inFlightDetail;
    expect(ctrlEmpty.getState().detail).toBeNull();
    expect(ctrlEmpty.getState().droppedStaleDetailCount).toBe(1);

    ctrl.dispose();
    ctrlEmpty.dispose();
  });

  it('W3B-R1-P1-06：冲突+备份不确定不掩盖且挂恢复锁；Apply 备份不确定/缺失不误用 Pop 文案或谎称仍保留', async () => {
    const snap = makeSnapshot();
    const gen = repoStore.selectRepo(snap.repoId);
    expect(repoStore.applySnapshot(snap, { generation: gen })).toBe(true);

    const repoOpState = createRepoOperationState();
    const activity = makeRealTestActivityController();
    const notices: ShellNoticeInput[] = [];
    let popCase: 'conflict_uncertain' | 'top_uncertain' = 'conflict_uncertain';
    let applyCase: 'uncertain' | 'missing' = 'uncertain';
    let ver = 10;

    setIpcTransportAdapter({
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        ver += 1;
        if (command === IPC_COMMANDS.REPO_STASH_POP) {
          const req = args?.request as StashPopRequest;
          if (popCase === 'conflict_uncertain') {
            const resp: StashMutationResponse = {
              operationId: req.operationId,
              targetStashOid: req.expectedStashOid,
              snapshot: makeSnapshot({
                stateVersion: ver,
                conflictCount: 1,
                conflictedPaths: ['src/app.ts'],
              }),
              hasConflicts: true,
              stashPreserved: false,
              stashDropped: false,
              dropStatus: 'Uncertain',
              preservationUncertain: true,
              dropError: {
                code: 'GitCliFailed',
                message: '写后状态探针失败',
                retryable: true,
                details: { reason: 'stash_pop_post_probe_failed' },
              },
            };
            return resp as T;
          }
          const resp: StashMutationResponse = {
            operationId: req.operationId,
            targetStashOid: req.expectedStashOid,
            snapshot: makeSnapshot({ stateVersion: ver }),
            hasConflicts: false,
            stashPreserved: false,
            stashDropped: false,
            dropStatus: 'Uncertain',
            preservationUncertain: true,
            dropError: null,
          };
          return resp as T;
        }
        if (command === IPC_COMMANDS.REPO_STASH_APPLY) {
          const req = args?.request as StashApplyRequest;
          if (applyCase === 'uncertain') {
            const resp: StashMutationResponse = {
              operationId: req.operationId,
              targetStashOid: req.expectedStashOid,
              snapshot: makeSnapshot({ stateVersion: ver }),
              hasConflicts: false,
              stashPreserved: false,
              stashDropped: false,
              dropStatus: 'Uncertain',
              preservationUncertain: true,
              dropError: null,
            };
            return resp as T;
          }
          const resp: StashMutationResponse = {
            operationId: req.operationId,
            targetStashOid: req.expectedStashOid,
            snapshot: makeSnapshot({ stateVersion: ver }),
            hasConflicts: false,
            stashPreserved: false,
            stashDropped: false,
            dropStatus: 'NotRequested',
            preservationUncertain: false,
            dropError: null,
          };
          return resp as T;
        }
        throw new Error(`Unexpected command: ${command}`);
      },
    });

    const stashOps = createStashOperations({
      activityController: activity.controller,
      repoOperationState: repoOpState,
      invokeCancelBackendOperation: async () => {},
      isSameActiveRepoSession: (id, g) =>
        repoStore.activeRepoId === id && repoStore.selectionGeneration === g,
      rescanRepoSnapshot: async () => makeSnapshot({ stateVersion: ver }),
      syncStoresAfterSnapshotApplied: () => {},
      bumpStashRefreshSeq: () => {},
      bumpHistoryRefreshSeq: () => {},
      switchToWorkingCopyView: () => {},
      setNotice: (n) => {
        notices.push(n);
      },
    });

    const unlockOnce = () => {
      const lockSeq = repoOpState.getWorkingCopyRecoveryLockSeq(snap.repoId, gen);
      const attemptSeq = repoOpState.beginRepoRefreshAttempt(snap.repoId, gen);
      repoOpState.recordRepoRefreshAccepted(snap.repoId, gen, {
        minLockSeq: lockSeq,
        minRefreshAttemptSeq: attemptSeq,
      });
    };

    // 1. 冲突 + dropError(stash_pop_post_probe_failed) + preservationUncertain=true：绝不声称已安全保留，且必须挂恢复锁
    const conflictUncertainRes = await stashOps.popStash({
      expectedStashOid: OID_STASH_0,
      refName: 'stash@{0}',
    });
    expect(conflictUncertainRes.hasConflicts).toBe(true);
    expect(conflictUncertainRes.backupStatus).toBe('uncertain');
    expect(conflictUncertainRes.needsRecovery).toBe(true);
    expect(conflictUncertainRes.conflictMessage).toContain('保留状态不确定');
    expect(conflictUncertainRes.conflictMessage).not.toContain('安全保留');
    expect(repoOpState.isRepoNeedsRecovery(snap.repoId, gen)).toBe(true);
    unlockOnce();

    // 2. 仅顶层 preservationUncertain=true（dropError 为 null）：独立挂起恢复锁
    popCase = 'top_uncertain';
    const topUncertainRes = await stashOps.popStash({
      expectedStashOid: OID_STASH_0,
      refName: 'stash@{0}',
    });
    expect(topUncertainRes.needsRecovery).toBe(true);
    expect(repoOpState.isRepoNeedsRecovery(snap.repoId, gen)).toBe(true);
    unlockOnce();

    // 3. Apply + preservationUncertain=true：挂起恢复锁，文案严禁出现 Pop 专属“自动删除未完成/手动删除”
    applyCase = 'uncertain';
    const applyUncertainRes = await stashOps.applyStash({
      expectedStashOid: OID_STASH_0,
      refName: 'stash@{0}',
    });
    expect(applyUncertainRes.needsRecovery).toBe(true);
    expect(applyUncertainRes.backupStatus).toBe('uncertain');
    expect(repoOpState.isRepoNeedsRecovery(snap.repoId, gen)).toBe(true);
    const applyUncertainNotice = notices[notices.length - 1];
    const applyUncertainText =
      typeof applyUncertainNotice === 'object' && applyUncertainNotice !== null
        ? `${applyUncertainNotice.title ?? ''} ${applyUncertainNotice.message} ${applyUncertainNotice.nextStep ?? ''}`
        : String(applyUncertainNotice ?? '');
    expect(applyUncertainText).not.toContain('自动删除');
    expect(applyUncertainText).not.toContain('手动删除');
    expect(buildStashApplyBackupWarningMessage(applyUncertainRes.response, 'stash@{0}')).toContain(
      '保留状态不确定',
    );
    unlockOnce();

    // 4. Apply + stashPreserved=false + preservationUncertain=false：绝不谎称“仍保留在列表中”
    applyCase = 'missing';
    const applyMissingRes = await stashOps.applyStash({
      expectedStashOid: OID_STASH_0,
      refName: 'stash@{0}',
    });
    expect(applyMissingRes.backupStatus).toBe('missing');
    expect(applyMissingRes.hasDropWarning).toBe(true);
    expect(applyMissingRes.dropWarningMessage).toContain('不在列表中');
    const applyMissingNotice = notices[notices.length - 1];
    expect(
      typeof applyMissingNotice === 'object' && applyMissingNotice !== null
        ? applyMissingNotice.message
        : '',
    ).not.toContain('仍保留在列表中');
  });

  it('W3B-R1-P1-07：Save Stash 展示 keepIndex 暂存区一致性警告、缺失 createdEntry 用真实 OID 不猜 stash@{0}，Apply 透出 IndexOnly 诊断', async () => {
    const snap = makeSnapshot();
    const gen = repoStore.selectRepo(snap.repoId);
    expect(repoStore.applySnapshot(snap, { generation: gen })).toBe(true);

    const repoOpState = createRepoOperationState();
    const activity = makeRealTestActivityController();
    const notices: ShellNoticeInput[] = [];
    let saveVariant: 'keep_index_warn' | 'missing_entry' = 'keep_index_warn';
    let ver = 20;

    setIpcTransportAdapter({
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        ver += 1;
        if (command === IPC_COMMANDS.REPO_STASH_SAVE) {
          const req = args?.request as StashSaveRequest;
          if (saveVariant === 'keep_index_warn') {
            const resp: StashSaveResponse = {
              operationId: req.operationId,
              snapshot: makeSnapshot({ stateVersion: ver }),
              createdStashOid: OID_STASH_0,
              identityUncertain: false,
              createdEntry: makeStashEntry(),
              diagnosticOutput:
                '警告：Stash 已创建，但写后核验发现当前暂存区树与 keepIndex=true 预期保留的写前暂存状态不一致，请立即核实暂存区内容',
            };
            return resp as T;
          }
          const resp: StashSaveResponse = {
            operationId: req.operationId,
            snapshot: makeSnapshot({ stateVersion: ver }),
            createdStashOid: OID_STASH_1,
            identityUncertain: false,
            createdEntry: null,
            diagnosticOutput: null,
          };
          return resp as T;
        }
        if (command === IPC_COMMANDS.REPO_STASH_APPLY) {
          const req = args?.request as StashApplyRequest;
          const resp: StashMutationResponse = {
            operationId: req.operationId,
            targetStashOid: req.expectedStashOid,
            snapshot: makeSnapshot({ stateVersion: ver }),
            hasConflicts: false,
            stashPreserved: true,
            stashDropped: false,
            dropStatus: 'NotRequested',
            preservationUncertain: false,
            dropError: null,
            diagnosticOutput:
              '提示：该 Stash 包含仅保存在暂存区（第二父）中的独有改动（src/staged.ts），本次未启用恢复暂存区选项',
          };
          return resp as T;
        }
        throw new Error(`Unexpected command: ${command}`);
      },
    });

    const stashOps = createStashOperations({
      activityController: activity.controller,
      repoOperationState: repoOpState,
      invokeCancelBackendOperation: async () => {},
      isSameActiveRepoSession: (id, g) =>
        repoStore.activeRepoId === id && repoStore.selectionGeneration === g,
      rescanRepoSnapshot: async () => makeSnapshot({ stateVersion: ver }),
      syncStoresAfterSnapshotApplied: () => {},
      bumpStashRefreshSeq: () => {},
      bumpHistoryRefreshSeq: () => {},
      switchToWorkingCopyView: () => {},
      setNotice: (n) => {
        notices.push(n);
      },
    });

    // 1. keepIndex 写后暂存区核验不一致（identityUncertain=false）：必须发出 warning/partial 告警且写入 Activity
    const warnSave = await stashOps.saveStash({ keepIndex: true });
    expect(warnSave.hasDiagnosticWarning).toBe(true);
    expect(warnSave.diagnosticWarning).toContain('keepIndex=true');
    const warnNotice = notices[notices.length - 1];
    expect(typeof warnNotice === 'object' && warnNotice?.level).toBe('warning');
    expect(typeof warnNotice === 'object' && warnNotice?.message).toContain('暂存区');
    const saveTask = activity.controller.getState().tasks[0];
    expect(saveTask?.lines.map((l) => l.text).join('\n')).toContain('keepIndex=true');

    // 2. createdEntry 缺失时使用真实 createdStashOid，绝不猜测 stash@{0}
    saveVariant = 'missing_entry';
    await stashOps.saveStash();
    const missingEntryNotice = notices[notices.length - 1];
    const missingMsg =
      typeof missingEntryNotice === 'object' && missingEntryNotice !== null
        ? missingEntryNotice.message
        : '';
    expect(missingMsg).toContain(OID_STASH_1.slice(0, 12));
    expect(missingMsg).not.toContain('stash@{0}');

    // 3. Apply 返回第二父独有暂存诊断：透出到结果与通知
    const applyDiagRes = await stashOps.applyStash({
      expectedStashOid: OID_STASH_0,
      refName: 'stash@{0}',
    });
    expect(applyDiagRes.diagnosticNotice).toContain('第二父');
    const applyDiagNotice = notices[notices.length - 1];
    expect(typeof applyDiagNotice === 'object' && applyDiagNotice?.level).toBe('warning');
    expect(typeof applyDiagNotice === 'object' && applyDiagNotice?.message).toContain('src/staged.ts');
  });

  it('W3B-R1-P1-08 / P1-09 / P1-10：关仓重开同仓旧 Pop 告警零污染、Drop 弹窗消费恢复锁、卸载清理 Drop 模态状态', async () => {
    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const ClientStashDetails = await compileClientSvelteComponent(
      'src/components/stash-view/StashDetails.svelte',
      host.renderer,
    );
    const ClientDropDialog = await compileClientSvelteComponent(
      'src/components/stash-view/StashDropConfirmDialog.svelte',
      host.renderer,
    );

    // 1. P1-08：同仓不同 selectionGeneration 的旧 Pop 迟到告警绝不污染新会话（使用可控 Promise 屏障）
    const popDeferred = createDeferred<StashMutationExecutionResult>();
    const root1 = host.createHostRoot();
    const entry = makeStashEntry();
    const detail = makeStashDetail({ entry });
    const dropOpenEvents: boolean[] = [];

    const mounted1 = mount(ClientStashDetails, {
      target: root1,
      renderer: host.renderer,
      props: {
        repoId: 'repo-stash-a',
        selectionGeneration: 1,
        selectedEntry: entry,
        detail,
        onSelectPreviewFile: () => {},
        onSwitchPreviewSource: () => {},
        onPopStash: () => popDeferred.promise,
        onDropStash: async () => undefined,
        onDropDialogOpenChange: (open: boolean) => {
          dropOpenEvents.push(open);
        },
      },
    });
    try {
      await flushMicrotasks(4);
      flushSync();
      host.dispatchEvent(host.findByTestId(root1, 'stash-pop-btn')!, 'click');
      await flushMicrotasks(4);
      flushSync();

      // 打开 Drop 确认框后再直接卸载（模拟切换视图），必须自动回调 onDropDialogOpenChange(false)
      // 先完成卸载前检查：先在第二个实例测试 Drop 卸载清理，此处先测试跨会话卸载隔离
      await unmount(mounted1);

      // 卸载后旧 Pop 返回告警，绝不抛错或污染
      popDeferred.resolve({
        kind: 'pop',
        response: {
          operationId: 'op-stale-pop',
          targetStashOid: OID_STASH_0,
          snapshot: makeSnapshot({ stateVersion: 99 }),
          hasConflicts: false,
          stashPreserved: true,
          stashDropped: false,
          dropStatus: 'Preserved',
          preservationUncertain: false,
          dropError: {
            code: 'ExternalLock',
            message: '旧会话告警',
            retryable: true,
            details: null,
          },
        },
        snapshotApplied: false,
        hasConflicts: false,
        backupStatus: 'preserved',
        needsRecovery: false,
        hasDropWarning: true,
        dropWarningMessage: '旧会话 Pop 告警',
        conflictMessage: null,
        diagnosticNotice: null,
      });
      await flushMicrotasks(6);
    } catch (err) {
      restoreGlobals();
      throw err;
    }

    // 2. P1-10：打开 Drop 确认框后卸载 StashDetails，自动触发 onDropDialogOpenChange(false)
    const root2 = host.createHostRoot();
    const mounted2 = mount(ClientStashDetails, {
      target: root2,
      renderer: host.renderer,
      props: {
        repoId: 'repo-stash-a',
        selectionGeneration: 2,
        selectedEntry: entry,
        detail,
        onSelectPreviewFile: () => {},
        onSwitchPreviewSource: () => {},
        onDropStash: async () => undefined,
        onDropDialogOpenChange: (open: boolean) => {
          dropOpenEvents.push(open);
        },
      },
    });
    try {
      await flushMicrotasks(4);
      flushSync();
      host.dispatchEvent(host.findByTestId(root2, 'stash-drop-btn')!, 'click');
      await flushMicrotasks(4);
      flushSync();
      expect(dropOpenEvents[dropOpenEvents.length - 1]).toBe(true);
    } finally {
      await unmount(mounted2);
    }
    expect(dropOpenEvents[dropOpenEvents.length - 1]).toBe(false);

    // 3. P1-09：StashDropConfirmDialog 在 needsRecovery=true 时禁用确认按钮并阻断点击
    const root3 = host.createHostRoot();
    let confirmedCount = 0;
    const mounted3 = mount(ClientDropDialog, {
      target: root3,
      renderer: host.renderer,
      props: {
        entry,
        needsRecovery: true,
        recoveryReason: '写后状态不确定，请先刷新恢复',
        onCancel: () => {},
        onConfirm: () => {
          confirmedCount += 1;
        },
      },
    });
    try {
      await flushMicrotasks(4);
      flushSync();
      expect(host.findByTestId(root3, 'stash-drop-recovery-blocked')).not.toBeNull();
      const confirmBtn = host.findByTestId(root3, 'stash-drop-confirm-btn')!;
      expect(confirmBtn.getAttribute('disabled')).not.toBeNull();
      host.dispatchEvent(confirmBtn, 'click');
      await flushMicrotasks(4);
      expect(confirmedCount).toBe(0);
    } finally {
      await unmount(mounted3);
      restoreGlobals();
    }

    // 4. P1-08：旧会话迟到不确定错误绝不覆盖新会话有效恢复锁
    const snapA = makeSnapshot({ repoId: 'repo-same-reopen', stateVersion: 1 });
    const gen1 = repoStore.selectRepo(snapA.repoId);
    repoStore.applySnapshot(snapA, { generation: gen1 });
    const opState = createRepoOperationState();
    const saveDeferred = createDeferred<StashSaveResponse>();

    setIpcTransportAdapter({
      async invoke<T>(command: string): Promise<T> {
        if (command === IPC_COMMANDS.REPO_STASH_SAVE) {
          return (await saveDeferred.promise) as T;
        }
        throw new Error(`Unexpected command: ${command}`);
      },
    });

    const ops = createStashOperations({
      activityController: makeRealTestActivityController().controller,
      repoOperationState: opState,
      invokeCancelBackendOperation: async () => {},
      isSameActiveRepoSession: (id, g) =>
        repoStore.activeRepoId === id && repoStore.selectionGeneration === g,
      rescanRepoSnapshot: async () => snapA,
      syncStoresAfterSnapshotApplied: () => {},
      bumpStashRefreshSeq: () => {},
      bumpHistoryRefreshSeq: () => {},
      switchToWorkingCopyView: () => {},
      setNotice: () => {},
    });

    const staleSavePromise = ops.saveStash({ message: '旧会话保存' });
    await flushMicrotasks(4);

    // 关仓（selectRepo(null)）并重开同一仓库（generation 推进为 gen2），且新会话无恢复锁
    repoStore.selectRepo(null);
    const gen2 = repoStore.selectRepo(snapA.repoId);
    expect(gen2).toBeGreaterThan(gen1);
    repoStore.applySnapshot(makeSnapshot({ repoId: snapA.repoId, stateVersion: 2 }), {
      generation: gen2,
    });

    // 旧会话保存以 writeOutcomeUncertain 失败返回 -> 绝不可污染新会话 gen2 的恢复锁状态
    saveDeferred.reject({
      code: 'GitCliFailed',
      message: '旧会话写后不确定',
      retryable: true,
      details: { writeOutcomeUncertain: true },
    });
    await expect(staleSavePromise).rejects.toMatchObject({ code: 'GitCliFailed' });
    expect(opState.isRepoNeedsRecovery(snapA.repoId, gen2)).toBe(false);
  });
});

describe('12B.4 Round 3 最终收口回归：P1-07 IndexOnly 诊断与备份/冲突告警并列呈现、P1-08 旧会话冲突零污染', () => {
  it('W3B-R1-P1-07：Apply 返回原备份不存在（stashPreserved=false）且同时存在 IndexOnly 第二父独有暂存诊断时，编排通知与 StashDetails 均并列展示不互相隐藏', async () => {
    const snap = makeSnapshot({ stateVersion: 40 });
    const gen = repoStore.selectRepo(snap.repoId);
    expect(repoStore.applySnapshot(snap, { generation: gen })).toBe(true);

    const repoOpState = createRepoOperationState();
    const activity = makeRealTestActivityController();
    const notices: ShellNoticeInput[] = [];
    const indexOnlyDiag =
      '提示：存在仅保存在第二父中的独有暂存改动未恢复（src/index-only-only.ts），本次未启用恢复暂存区选项';
    let scenario: 'missing_backup_with_index_only' | 'conflict_with_index_only' =
      'missing_backup_with_index_only';
    let ver = 40;

    setIpcTransportAdapter({
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        ver += 1;
        if (command === IPC_COMMANDS.REPO_STASH_APPLY) {
          const req = args?.request as StashApplyRequest;
          if (scenario === 'missing_backup_with_index_only') {
            const resp: StashMutationResponse = {
              operationId: req.operationId,
              targetStashOid: req.expectedStashOid,
              snapshot: makeSnapshot({ stateVersion: ver }),
              hasConflicts: false,
              stashPreserved: false,
              stashDropped: false,
              dropStatus: 'NotRequested',
              preservationUncertain: false,
              dropError: null,
              diagnosticOutput: indexOnlyDiag,
            };
            return resp as T;
          }
          const resp: StashMutationResponse = {
            operationId: req.operationId,
            targetStashOid: req.expectedStashOid,
            snapshot: makeSnapshot({
              stateVersion: ver,
              conflictCount: 1,
              conflictedPaths: ['src/app.ts'],
            }),
            hasConflicts: true,
            stashPreserved: true,
            stashDropped: false,
            dropStatus: 'Preserved',
            preservationUncertain: false,
            dropError: null,
            diagnosticOutput: indexOnlyDiag,
          };
          return resp as T;
        }
        throw new Error(`Unexpected command: ${command}`);
      },
    });

    const stashOps = createStashOperations({
      activityController: activity.controller,
      repoOperationState: repoOpState,
      invokeCancelBackendOperation: async () => {},
      isSameActiveRepoSession: (id, g) =>
        repoStore.activeRepoId === id && repoStore.selectionGeneration === g,
      rescanRepoSnapshot: async () => makeSnapshot({ stateVersion: ver }),
      syncStoresAfterSnapshotApplied: () => {},
      bumpStashRefreshSeq: () => {},
      bumpHistoryRefreshSeq: () => {},
      switchToWorkingCopyView: () => {},
      setNotice: (n) => {
        notices.push(n);
      },
    });

    // 1. 组合场景 A：备份缺失 + IndexOnly 诊断同时成立
    const combinedRes = await stashOps.applyStash({
      expectedStashOid: OID_STASH_0,
      refName: 'stash@{0}',
      restoreIndex: false,
    });
    expect(combinedRes.hasDropWarning).toBe(true);
    expect(combinedRes.dropWarningMessage).toContain('不在列表中');
    expect(combinedRes.diagnosticNotice).toContain('src/index-only-only.ts');

    const latestNotice = notices[notices.length - 1];
    expect(typeof latestNotice === 'object' && latestNotice !== null).toBe(true);
    if (typeof latestNotice === 'object' && latestNotice !== null) {
      expect(latestNotice.message).toContain('不在列表中');
      expect(latestNotice.message).toContain('src/index-only-only.ts');
      expect(latestNotice.message).toContain('第二父');
      expect(latestNotice.nextStep ?? '').toContain('--index');
    }

    // 2. 在真实 StashDetails.svelte 中验证：原备份缺失告警横幅与 IndexOnly 诊断横幅同时并列呈现
    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const ClientStashDetails = await compileClientSvelteComponent(
      'src/components/stash-view/StashDetails.svelte',
      host.renderer,
    );
    const root = host.createHostRoot();
    const entry = makeStashEntry();
    const detail = makeStashDetail({ entry });

    const mounted = mount(ClientStashDetails, {
      target: root,
      renderer: host.renderer,
      props: {
        repoId: snap.repoId,
        selectionGeneration: gen,
        selectedEntry: entry,
        detail,
        onSelectPreviewFile: () => {},
        onSwitchPreviewSource: () => {},
        onApplyStash: (input: {
          readonly repoId?: string;
          readonly expectedStashOid: string;
          readonly refName?: string;
          readonly restoreIndex?: boolean;
        }) => stashOps.applyStash(input),
      },
    });
    try {
      await flushMicrotasks(4);
      flushSync();

      // 触发备份缺失 + IndexOnly 组合场景
      host.dispatchEvent(host.findByTestId(root, 'stash-apply-btn')!, 'click');
      await flushMicrotasks(10);
      flushSync();

      const dropWarningBanner = host.findByTestId(root, 'stash-pop-drop-error-banner');
      const diagBanner = host.findByTestId(root, 'stash-diagnostic-notice-banner');
      expect(dropWarningBanner).not.toBeNull();
      expect(diagBanner).not.toBeNull();
      expect(host.getTextContent(dropWarningBanner!)).toContain('不在列表中');
      expect(host.getTextContent(diagBanner!)).toContain('src/index-only-only.ts');
      expect(host.getTextContent(diagBanner!)).toContain('IndexOnly');
      expect(diagBanner!.getAttribute('data-index-only-warning')).toBe('true');

      // 3. 组合场景 B：冲突 + IndexOnly 诊断同时成立时亦并列呈现
      scenario = 'conflict_with_index_only';
      host.dispatchEvent(host.findByTestId(root, 'stash-apply-btn')!, 'click');
      await flushMicrotasks(10);
      flushSync();

      const conflictBanner = host.findByTestId(root, 'stash-mutation-conflict-banner');
      const diagBannerWithConflict = host.findByTestId(
        root,
        'stash-diagnostic-notice-banner',
      );
      expect(conflictBanner).not.toBeNull();
      expect(diagBannerWithConflict).not.toBeNull();
      expect(host.getTextContent(diagBannerWithConflict!)).toContain(
        'src/index-only-only.ts',
      );
    } finally {
      await unmount(mounted);
      restoreGlobals();
    }
  });

  it('W3B-R1-P1-08：同仓 v50 发起 Pop 挂起、关仓重开接纳干净 v51 后，旧 Pop 迟到返回带冲突 v52 绝不污染 Activity 活跃冲突跟踪', async () => {
    const repoId = 'repo-reopen-pop-conflict';
    const snapV50 = makeSnapshot({ repoId, stateVersion: 50, conflictCount: 0 });
    const gen1 = repoStore.selectRepo(repoId);
    expect(repoStore.applySnapshot(snapV50, { generation: gen1 })).toBe(true);

    const activity = makeRealTestActivityController();
    activity.controller.setActiveRepo?.(repoId, gen1);
    activity.controller.syncRepoSnapshot?.(snapV50, {
      setActive: true,
      selectionGeneration: gen1,
    });

    const popBarrier = createDeferred<StashMutationResponse>();
    setIpcTransportAdapter({
      async invoke<T>(command: string): Promise<T> {
        if (command === IPC_COMMANDS.REPO_STASH_POP) {
          return (await popBarrier.promise) as T;
        }
        throw new Error(`Unexpected command: ${command}`);
      },
    });

    const stashOps = createStashOperations({
      activityController: activity.controller,
      repoOperationState: createRepoOperationState(),
      invokeCancelBackendOperation: async () => {},
      isSameActiveRepoSession: (id, g) =>
        repoStore.activeRepoId === id && repoStore.selectionGeneration === g,
      rescanRepoSnapshot: async () => snapV50,
      syncStoresAfterSnapshotApplied: () => {},
      bumpStashRefreshSeq: () => {},
      bumpHistoryRefreshSeq: () => {},
      switchToWorkingCopyView: () => {},
      setNotice: () => {},
    });

    // 1. 旧会话（gen1, v50）发起 Pop 并挂起
    const oldPopPromise = stashOps.popStash({
      repoId,
      expectedStashOid: OID_STASH_0,
      refName: 'stash@{0}',
    });
    await flushMicrotasks(4);

    // 2. 关仓并重开同一仓库（新 selectionGeneration=gen2），接纳干净 v51 快照
    repoStore.selectRepo(null);
    const gen2 = repoStore.selectRepo(repoId);
    expect(gen2).toBeGreaterThan(gen1);
    const cleanV51 = makeSnapshot({
      repoId,
      stateVersion: 51,
      conflictCount: 0,
      conflictedPaths: [],
    });
    expect(repoStore.applySnapshot(cleanV51, { generation: gen2 })).toBe(true);
    activity.controller.setActiveRepo?.(repoId, gen2);
    activity.controller.syncRepoSnapshot?.(cleanV51, {
      setActive: true,
      selectionGeneration: gen2,
    });
    expect(activity.controller.getState().summary.conflictCount).toBe(0);

    // 3. 旧 Pop 返回更高版本 v52 的冲突响应 -> 必须仅保留历史终态，绝不污染当前会话的活跃冲突计数与跟踪
    popBarrier.resolve({
      operationId: 'op-stale-pop-v52',
      targetStashOid: OID_STASH_0,
      snapshot: makeSnapshot({
        repoId,
        stateVersion: 52,
        conflictCount: 1,
        conflictedPaths: ['src/app.ts'],
      }),
      hasConflicts: true,
      stashPreserved: true,
      stashDropped: false,
      dropStatus: 'Preserved',
      preservationUncertain: false,
      dropError: null,
      diagnosticOutput: null,
    });
    await oldPopPromise;

    expect(repoStore.stateVersion).toBe(51);
    expect(repoStore.snapshot?.conflictCount).toBe(0);
    const finalSummary = activity.controller.getState().summary;
    expect(finalSummary.conflictCount).toBe(0);
    expect(finalSummary.hasConflict).toBe(false);
    // 历史任务本身记录冲突终态以保留审计线索，但当前会话活跃冲突跟踪绝不被污染
    expect(activity.getConflictTasks()).toHaveLength(1);
    const tracking = activity.controller
      .getState()
      .repoConflictTracking?.get(repoId);
    expect(tracking?.hasUnresolvedConflicts).toBe(false);
    expect(tracking?.pendingRescanConflict).toBe(false);
    expect(tracking?.snapshotStateVersion).toBe(51);
  });
});
