import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { render } from 'svelte/server';
import { describe, expect, it, vi } from 'vitest';
import {
  IPC_COMMANDS,
  createIpcChannel,
  getActiveIpcChannelCount,
  setIpcTransportAdapter,
  type AiGenerateCommitRequest,
  type AllowedActions,
  type CommandError,
  type CommitRequest,
  type IpcChannelLike,
  type IpcStreamFrame,
  type RepoSnapshot,
} from '$lib/ipc';
import type {
  AmendBaselineRequest,
  AmendBaselineResponse,
  RefEntry,
  RefTreeSnapshot,
} from '$lib/ipc_m11';
import {
  createAiControlsController,
  createDraftStore,
  deriveAmendBaselineState,
  evaluateAmendPushedRiskFromRefs,
  formatUpstreamRefLabel,
  getAmendUnavailableReason,
  type AiGenerationTransport,
  type AmendBaselineLoader,
} from '$stores/draft.svelte';
import type { ComponentProps } from 'svelte';
import Composer from '../../src/components/working-copy/Composer.svelte';
import {
  compileClientSvelteComponent,
  createInMemorySvelteRenderer,
  flushSync,
  mount,
  unmount,
} from '../ui/a-shared';
type ComposerProps = ComponentProps<typeof Composer>;

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const REPO_ROOT = path.resolve(__dirname, '../..');

const HEAD_OID_NORMAL = '1111111111111111111111111111111111111111';
const PARENT_OID_1 = '2222222222222222222222222222222222222222';
const PARENT_OID_2 = '3333333333333333333333333333333333333333';
const HEAD_OID_NEXT = '4444444444444444444444444444444444444444';
const HEAD_OID_ROOT = 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa';
const HEAD_OID_MERGE = 'bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb';

/** 构造测试用仓库快照（纯内存隔离，不触碰宿主文件系统或真实配置） */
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
    repoId: 'repo-11b3',
    worktreePath: '/tmp/turret-11b3',
    gitDirPath: '/tmp/turret-11b3/.git',
    stateVersion: 10,
    indexVersion: 4,
    headKind: 'Normal',
    headBranch: 'main',
    headOid: HEAD_OID_NORMAL,
    operationKind: 'None',
    operationStep: null,
    operationTotal: null,
    conflictCount: 0,
    conflictedPaths: [],
    files: [],
    ...overrides,
    allowedActions: {
      ...defaultAllowed,
      ...(overrides.allowedActions ?? {}),
    },
  };
}

/** 构造严格对齐冻结契约的 AmendBaselineResponse 响应 */
function makeAmendBaseline(
  overrides: Partial<AmendBaselineResponse> = {},
): AmendBaselineResponse {
  return {
    repoId: 'repo-11b3',
    stateVersion: 10,
    indexVersion: 4,
    headOid: HEAD_OID_NORMAL,
    parentOids: [PARENT_OID_1],
    subject: 'feat(head): previous commit subject',
    body: 'Previous commit body line 1\nPrevious commit body line 2',
    isRootCommit: false,
    isMergeCommit: false,
    isPushedToUpstream: false,
    upstreamRef: null,
    canAmendMessageOnly: true,
    ...overrides,
  };
}

/** 刷新多轮微任务队列，等待异步 Channel 与 IPC Promise 链路落定 */
async function flushMicrotasks(rounds = 6): Promise<void> {
  for (let i = 0; i < rounds; i += 1) {
    await Promise.resolve();
  }
}

interface MockAiCall {
  request: AiGenerateCommitRequest;
  channel: IpcChannelLike<IpcStreamFrame>;
  emit: (frame: IpcStreamFrame) => void;
  resolveInvoke: () => void;
  rejectInvoke: (err: unknown) => void;
}

/** 构造可控 AI 传输层测试替身（复用真实 createIpcChannel 并校验零 Channel 泄漏） */
function createMockAiTransport() {
  const calls: MockAiCall[] = [];
  const cancelledRequestIds: string[] = [];

  const generateCommitMessage = vi.fn(
    (
      request: AiGenerateCommitRequest,
      channel: IpcChannelLike<IpcStreamFrame>,
    ): Promise<void> => {
      let resolveInvoke!: () => void;
      let rejectInvoke!: (err: unknown) => void;
      const promise = new Promise<void>((resolve, reject) => {
        resolveInvoke = resolve;
        rejectInvoke = reject;
      });
      calls.push({
        request,
        channel,
        emit: (frame) => {
          channel.emitLocal?.(frame);
        },
        resolveInvoke,
        rejectInvoke,
      });
      return promise;
    },
  );

  const cancelGeneration = vi.fn((requestId: string): void => {
    cancelledRequestIds.push(requestId);
  });

  const transport: AiGenerationTransport = {
    createChannel: (onMessage, binding) =>
      createIpcChannel<IpcStreamFrame>(onMessage, binding),
    generateCommitMessage,
    cancelGeneration,
  };

  return {
    transport,
    calls,
    cancelledRequestIds,
    generateCommitMessage,
    cancelGeneration,
    getLastCall(): MockAiCall {
      const last = calls[calls.length - 1];
      if (!last) {
        throw new Error('Expected at least one AI generation call');
      }
      return last;
    },
  };
}

describe('11B.3 原稿勾选与取消 Amend 可逆恢复（b04）', () => {
  it('勾选 Amend 时保存普通原稿并回填 HEAD 基准，修改后取消勾选无损恢复原稿并支持反复切换', async () => {
    const baseline = makeAmendBaseline();
    const loader = vi.fn<AmendBaselineLoader>(async (req) => {
      expect(req).toEqual({ repoId: 'repo-11b3' });
      return baseline;
    });

    const store = createDraftStore({
      repoId: 'repo-11b3',
      indexVersion: 4,
      headOid: HEAD_OID_NORMAL,
      headKind: 'Normal',
      initialSubject: 'wip: normal mode subject',
      initialBody: 'Normal body line 1\n\nNormal body line 2',
      amendBaselineLoader: loader,
    });

    // 1. 勾选 Amend：保存原稿备份并回填 HEAD 提交说明
    const enableRes = await store.setAmend(true);
    expect(enableRes.ok).toBe(true);
    expect(enableRes.stale).toBe(false);
    expect(enableRes.amend).toBe(true);
    expect(loader).toHaveBeenCalledTimes(1);
    expect(store.amend).toBe(true);
    expect(store.amendBaselineLoading).toBe(false);
    expect(store.preAmendDraft).toEqual({
      subject: 'wip: normal mode subject',
      body: 'Normal body line 1\n\nNormal body line 2',
    });
    expect(store.subject).toBe(baseline.subject);
    expect(store.body).toBe(baseline.body);
    expect(store.amendBaseline).toMatchObject({
      headOid: HEAD_OID_NORMAL,
      headSubject: baseline.subject,
      headBody: baseline.body,
      hasHead: true,
      canAmend: true,
      allowMessageOnlyAmend: true,
      parentCount: 1,
      aiDiffParentOid: PARENT_OID_1,
      isRootCommit: false,
      isMergeCommit: false,
      isPushedToUpstream: false,
      warningMessage: null,
    });

    // 2. 在 Amend 模式下改写草稿，随后取消勾选 Amend：必须无损恢复普通原稿并清空 Amend 基准提示
    store.setSubject('feat(head): edited while amending');
    store.setBody('Edited amend body');
    expect(store.subject).toBe('feat(head): edited while amending');

    const disableRes = await store.toggleAmend();
    expect(disableRes.ok).toBe(true);
    expect(disableRes.stale).toBe(false);
    expect(disableRes.amend).toBe(false);
    expect(store.amend).toBe(false);
    expect(store.preAmendDraft).toBeNull();
    expect(store.amendBaseline).toBeNull();
    expect(store.amendBaselineError).toBeNull();
    expect(store.subject).toBe('wip: normal mode subject');
    expect(store.body).toBe('Normal body line 1\n\nNormal body line 2');

    // 3. 修改普通原稿后再次 toggleAmend(true) 再取消：备份随最新普通原稿同步更新
    store.setSubject('wip: normal mode subject v2');
    const secondEnable = await store.toggleAmend();
    expect(secondEnable.ok).toBe(true);
    expect(store.subject).toBe(baseline.subject);
    expect(store.preAmendDraft?.subject).toBe('wip: normal mode subject v2');

    await store.setAmend(false);
    expect(store.subject).toBe('wip: normal mode subject v2');
    expect(store.body).toBe('Normal body line 1\n\nNormal body line 2');
  });

  it('AmendBaseline 异步加载期间用户抢先手改草稿时，晚到的基准响应仅写入元数据绝不覆盖手改内容，取消仍恢复原稿', async () => {
    let resolveBaseline!: (resp: AmendBaselineResponse) => void;
    const loader: AmendBaselineLoader = () =>
      new Promise<AmendBaselineResponse>((resolve) => {
        resolveBaseline = resolve;
      });

    const store = createDraftStore({
      repoId: 'repo-11b3',
      indexVersion: 4,
      headOid: HEAD_OID_NORMAL,
      initialSubject: 'normal draft before amend',
      initialBody: 'normal body before amend',
    });

    const pendingToggle = store.setAmend(true, { baselineLoader: loader });
    expect(store.amend).toBe(true);
    expect(store.amendBaselineLoading).toBe(true);

    // 基准尚未返回时用户手改标题与正文
    store.setSubject('user typed amend subject first');
    store.setBody('user typed amend body first');

    resolveBaseline(
      makeAmendBaseline({
        subject: 'old head subject should not overwrite',
        body: 'old head body should not overwrite',
        isPushedToUpstream: true,
        upstreamRef: 'refs/remotes/origin/main',
      }),
    );

    const res = await pendingToggle;
    expect(res.ok).toBe(true);
    expect(store.amendBaselineLoading).toBe(false);
    expect(store.amendBaseline?.isPushedToUpstream).toBe(true);
    expect(store.subject).toBe('user typed amend subject first');
    expect(store.body).toBe('user typed amend body first');

    // 取消勾选仍完整恢复最初普通模式原稿
    await store.setAmend(false);
    expect(store.subject).toBe('normal draft before amend');
    expect(store.body).toBe('normal body before amend');
  });
});

describe('11B.3 无新暂存仅改说明提交与有暂存修正提交（b04）', () => {
  it('无新暂存（stagedCount=0 / canCommit=false）勾选 Amend 允许仅改说明提交，成功后清空原稿备份并回到普通模式', async () => {
    const store = createDraftStore({
      repoId: 'repo-11b3',
      indexVersion: 4,
      headOid: HEAD_OID_NORMAL,
      initialSubject: 'normal draft to be cleared on amend success',
      initialBody: 'normal body to be cleared',
    });

    const noStagedSnap = makeSnapshot({
      allowedActions: {
        hasStagedChanges: false,
        canCommit: false,
        canStage: true,
        canUnstage: false,
        canContinueOperation: false,
        canSkipOperation: false,
        canAbortOperation: false,
        canCreateBranchAtHead: true,
      },
    });

    // 普通模式下无暂存变更时禁用提交按钮
    const normalHtml = render(Composer, {
      props: { store, snapshot: noStagedSnap },
    }).body;
    expect(normalHtml).toMatch(/data-testid="composer-commit-button"[^>]*disabled/);

    // 勾选 Amend 并加载基准后，即使无暂存变更也启用提交按钮并展示仅改说明文案
    await store.setAmend(true, {
      baselineLoader: async () =>
        makeAmendBaseline({
          subject: 'docs: clarify previous commit title',
          body: 'Updated explanation only.',
          canAmendMessageOnly: true,
        }),
    });

    const amendProps: ComposerProps = {
      store,
      snapshot: noStagedSnap,
    };
    const amendHtml = render(Composer, { props: amendProps }).body;
    expect(amendHtml).toContain('data-amend="true"');
    expect(amendHtml).toContain('data-message-only-amend="true"');
    expect(amendHtml).toContain('data-testid="composer-amend-message-only-note"');
    expect(amendHtml).toContain('Amend（仅改说明）');
    expect(amendHtml).not.toMatch(/data-testid="composer-commit-button"[^>]*disabled/);

    // 提交透传 amend: true，成功后清空原稿备份、Amend 基准与草稿并回到普通模式
    const captured: CommitRequest[] = [];
    const postCommitSnap = makeSnapshot({
      stateVersion: 11,
      indexVersion: 4,
      headOid: HEAD_OID_NEXT,
      allowedActions: {
        hasStagedChanges: false,
        canCommit: false,
        canStage: true,
        canUnstage: false,
        canContinueOperation: false,
        canSkipOperation: false,
        canAbortOperation: false,
        canCreateBranchAtHead: true,
      },
    });

    const commitRes = await store.commit(
      {
        repoId: 'repo-11b3',
        stateVersion: 10,
        indexVersion: 4,
        operationId: 'op-amend-msg-only-1',
      },
      async (req) => {
        captured.push(req);
        return postCommitSnap;
      },
    );

    expect(commitRes.ok).toBe(true);
    expect(commitRes.stale).toBe(false);
    expect(captured).toHaveLength(1);
    expect(captured[0]).toEqual({
      repoId: 'repo-11b3',
      subject: 'docs: clarify previous commit title',
      body: 'Updated explanation only.',
      amend: true,
      noVerify: false,
      operationId: 'op-amend-msg-only-1',
      expectedStateVersion: 10,
      expectedIndexVersion: 4,
    });

    expect(store.amend).toBe(false);
    expect(store.preAmendDraft).toBeNull();
    expect(store.amendBaseline).toBeNull();
    expect(store.amendBaselineError).toBeNull();
    expect(store.subject).toBe('');
    expect(store.body).toBe('');
    expect(store.knownHeadOid).toBe(HEAD_OID_NEXT);
  });

  it('有暂存变更的 Amend 显示 Amend Commit 并在失败时完整保留 Amend 状态、草稿与普通原稿备份', async () => {
    const store = createDraftStore({
      repoId: 'repo-11b3',
      indexVersion: 4,
      headOid: HEAD_OID_NORMAL,
      initialSubject: 'normal draft preserved on amend fail',
      initialBody: 'normal body preserved on amend fail',
    });

    await store.setAmend(true, {
      baselineLoader: async () =>
        makeAmendBaseline({
          subject: 'feat: fold staged fix into HEAD',
          body: 'Folded fix body.',
        }),
    });

    const stagedSnap = makeSnapshot({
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

    const stagedHtml = render(Composer, {
      props: { store, snapshot: stagedSnap },
    }).body;
    expect(stagedHtml).toContain('data-amend="true"');
    expect(stagedHtml).toContain('data-message-only-amend="false"');
    expect(stagedHtml).not.toContain('data-testid="composer-amend-message-only-note"');
    expect(stagedHtml).toContain('Amend Commit');
    expect(stagedHtml).not.toMatch(/data-testid="composer-commit-button"[^>]*disabled/);

    // 模拟 commit-msg Hook 拒绝：必须保留 Amend 模式、当前草稿和普通原稿备份
    const failRes = await store.commit(
      { repoId: 'repo-11b3', stateVersion: 10, indexVersion: 4 },
      async () => {
        const err: CommandError = {
          code: 'HookFailed',
          message: 'commit-msg hook rejected amend message',
          retryable: false,
          details: { stderr: 'commit-msg: missing scope' },
        };
        throw err;
      },
    );

    expect(failRes.ok).toBe(false);
    expect(store.amend).toBe(true);
    expect(store.subject).toBe('feat: fold staged fix into HEAD');
    expect(store.preAmendDraft).toEqual({
      subject: 'normal draft preserved on amend fail',
      body: 'normal body preserved on amend fail',
    });

    // 此时取消勾选 Amend 仍可无损回到最初普通模式原稿
    await store.setAmend(false);
    expect(store.amend).toBe(false);
    expect(store.subject).toBe('normal draft preserved on amend fail');
    expect(store.body).toBe('normal body preserved on amend fail');
  });

  it('Amend 基准尚在加载期间阻止提交与 AI 生成，避免提交未就绪内容或误用旧基准', async () => {
    let resolveLoader!: (resp: AmendBaselineResponse) => void;
    const loader: AmendBaselineLoader = () =>
      new Promise<AmendBaselineResponse>((resolve) => {
        resolveLoader = resolve;
      });

    const store = createDraftStore({
      repoId: 'repo-11b3',
      indexVersion: 4,
      headOid: HEAD_OID_NORMAL,
      initialSubject: 'normal draft',
    });
    const snap = makeSnapshot();

    const pendingToggle = store.setAmend(true, { baselineLoader: loader });
    expect(store.amendBaselineLoading).toBe(true);

    // 1. Composer 展示加载中状态并禁用提交按钮
    const loadingHtml = render(Composer, {
      props: { store, snapshot: snap },
    }).body;
    expect(loadingHtml).toContain('data-amend-loading="true"');
    expect(loadingHtml).toContain('data-testid="composer-amend-loading"');
    expect(loadingHtml).toMatch(/data-testid="composer-commit-button"[^>]*disabled/);

    // 2. store.commit 拒绝加载中提交
    const executor = vi.fn(async () => makeSnapshot({ stateVersion: 11 }));
    const blockedCommit = await store.commit(
      { repoId: 'repo-11b3', stateVersion: 10, indexVersion: 4 },
      executor,
    );
    expect(blockedCommit.ok).toBe(false);
    expect(blockedCommit.error?.code).toBe('InvalidInput');
    expect(executor).not.toHaveBeenCalled();

    // 3. AiControlsController 在加载基准期间暂禁触发生成
    const aiCtrl = createAiControlsController({
      getStore: () => store,
      getActions: () => null,
      getSnapshot: () => snap,
      getAiConfigured: () => true,
    });
    expect(aiCtrl.canStartGenerate).toBe(false);
    expect(aiCtrl.generateDisabledReason).toContain('Amend 基准');

    resolveLoader(makeAmendBaseline());
    await pendingToggle;
    expect(store.amendBaselineLoading).toBe(false);
    expect(aiCtrl.canStartGenerate).toBe(true);
  });
});

describe('11B.3 已推送至上游提示（只提示不阻断，b04）', () => {
  it('isPushedToUpstream=true 时展示包含上游分支名的 warningMessage，且绝不阻断 UI 按钮或 store.commit', async () => {
    expect(formatUpstreamRefLabel('refs/remotes/origin/main')).toBe('origin/main');
    expect(formatUpstreamRefLabel('  ')).toBeNull();

    const store = createDraftStore({
      repoId: 'repo-11b3',
      indexVersion: 4,
      headOid: HEAD_OID_NORMAL,
    });

    await store.setAmend(true, {
      baselineLoader: async () =>
        makeAmendBaseline({
          subject: 'fix: pushed head commit',
          body: 'Already on origin/main',
          isPushedToUpstream: true,
          upstreamRef: 'refs/remotes/origin/main',
        }),
    });

    expect(store.amendBaseline?.isPushedToUpstream).toBe(true);
    expect(store.amendBaseline?.warningMessage).toContain('origin/main');
    expect(store.amendBaseline?.warningMessage).toContain('不会阻断');

    const html = render(Composer, {
      props: { store, snapshot: makeSnapshot() },
    }).body;
    expect(html).toContain('data-amend-pushed="true"');
    expect(html).toContain('data-testid="composer-amend-pushed-warning"');
    expect(html).toContain('data-upstream-ref="refs/remotes/origin/main"');
    expect(html).toContain('origin/main');
    // 提交按钮仍可用，绝不阻断
    expect(html).not.toMatch(/data-testid="composer-commit-button"[^>]*disabled/);

    const sent: CommitRequest[] = [];
    const res = await store.commit(
      { repoId: 'repo-11b3', stateVersion: 10, indexVersion: 4 },
      async (req) => {
        sent.push(req);
        return makeSnapshot({ stateVersion: 11, headOid: HEAD_OID_NEXT });
      },
    );
    expect(res.ok).toBe(true);
    expect(sent[0]?.amend).toBe(true);
  });
});

describe('11B.3 根提交与多父合并提交 Amend 基准（b04）', () => {
  it('根提交（0 父）派生 isRootCommit=true、parentCount=0、aiDiffParentOid=null 并渲染根提交说明', async () => {
    const derived = deriveAmendBaselineState(
      makeAmendBaseline({
        headOid: HEAD_OID_ROOT,
        parentOids: [],
        subject: 'chore: initial root commit',
        body: 'Root commit body',
        isRootCommit: true,
        isMergeCommit: false,
      }),
    );

    expect(derived.isRootCommit).toBe(true);
    expect(derived.isMergeCommit).toBe(false);
    expect(derived.parentCount).toBe(0);
    expect(derived.aiDiffParentOid).toBeNull();
    expect(derived.commitStructureNote).toContain('根提交');
    expect(derived.commitStructureNote).toContain('空树');

    const store = createDraftStore({
      repoId: 'repo-11b3',
      indexVersion: 4,
      headOid: HEAD_OID_ROOT,
    });
    await store.setAmend(true, {
      baselineLoader: async () =>
        makeAmendBaseline({
          headOid: HEAD_OID_ROOT,
          parentOids: [],
          subject: 'chore: initial root commit',
          body: 'Root commit body',
          isRootCommit: true,
          isMergeCommit: false,
        }),
    });

    expect(store.effectiveAiBaseOid).toBeNull();
    expect(store.resolveAiBaseOid(HEAD_OID_ROOT)).toBeNull();

    const html = render(Composer, {
      props: { store, snapshot: makeSnapshot({ headOid: HEAD_OID_ROOT }) },
    }).body;
    expect(html).toContain('data-testid="composer-amend-structure-note"');
    expect(html).toContain('data-commit-structure="root"');
    expect(html).toContain('data-parent-count="0"');
    expect(html).toContain('根提交 Amend 基准');
  });

  it('多父合并提交（2+ 父）派生 isMergeCommit=true、parentCount=2、aiDiffParentOid=parentOids[0] 并渲染合并提交说明', async () => {
    const store = createDraftStore({
      repoId: 'repo-11b3',
      indexVersion: 4,
      headOid: HEAD_OID_MERGE,
    });
    await store.setAmend(true, {
      baselineLoader: async () =>
        makeAmendBaseline({
          headOid: HEAD_OID_MERGE,
          parentOids: [PARENT_OID_1, PARENT_OID_2],
          subject: 'Merge branch feature/amend into main',
          body: 'Preserve both parents on amend',
          isRootCommit: false,
          isMergeCommit: true,
        }),
    });

    expect(store.amendBaseline?.isMergeCommit).toBe(true);
    expect(store.amendBaseline?.isRootCommit).toBe(false);
    expect(store.amendBaseline?.parentCount).toBe(2);
    expect(store.amendBaseline?.aiDiffParentOid).toBe(PARENT_OID_1);
    expect(store.effectiveAiBaseOid).toBe(PARENT_OID_1);
    expect(store.resolveAiBaseOid(HEAD_OID_MERGE)).toBe(PARENT_OID_1);

    const html = render(Composer, {
      props: { store, snapshot: makeSnapshot({ headOid: HEAD_OID_MERGE }) },
    }).body;
    expect(html).toContain('data-testid="composer-amend-structure-note"');
    expect(html).toContain('data-commit-structure="merge"');
    expect(html).toContain('data-parent-count="2"');
    expect(html).toContain('多父合并提交 Amend 基准');
    expect(html).toContain('HEAD^1');
  });
});

describe('11B.3 切换 Amend 即停 AI 且再生成使用最新基准（b04）', () => {
  it('普通模式流式生成（含 direct 模式）勾选 Amend 立即停止并恢复干净原稿备份；随后 AI 生成使用首父基准；取消 Amend 即停 AI 并切回普通 HEAD 基准', async () => {
    const mock = createMockAiTransport();
    const store = createDraftStore({
      repoId: 'repo-11b3',
      indexVersion: 4,
      headOid: HEAD_OID_MERGE,
      headKind: 'Normal',
      initialSubject: 'normal: original user subject',
      initialBody: 'normal: original user body',
      aiTransport: mock.transport,
    });

    const snap = makeSnapshot({ headOid: HEAD_OID_MERGE });
    const controller = createAiControlsController({
      getStore: () => store,
      getActions: () => null,
      getSnapshot: () => snap,
      getAiConfigured: () => true,
      getTransport: () => mock.transport,
    });

    // 1. 普通模式下启动 direct 模式 AI 生成，AI 写入临时内容
    const normalHandle = store.startAiGeneration({
      repoId: 'repo-11b3',
      indexVersion: 4,
      applyMode: 'direct',
    });
    expect(normalHandle.started).toBe(true);
    expect(normalHandle.request?.commitMode).toBe('normal');
    expect(normalHandle.request?.baseOid).toBe(HEAD_OID_MERGE);
    await flushMicrotasks();

    const firstCall = mock.getLastCall();
    firstCall.emit({
      kind: 'delta',
      requestId: firstCall.request.requestId,
      operationId: firstCall.request.operationId,
      seq: 1,
      chunk: 'ai temp normal subject\n\nai temp normal body',
    });
    expect(store.subject).toBe('ai temp normal subject');

    // 2. 勾选 Amend：必须立即停止在途 AI（amend_toggled）、先回滚出真实普通原稿存入 preAmendDraft，再加载合并提交基准
    const amendToggleRes = await store.setAmend(true, {
      baselineLoader: async () =>
        makeAmendBaseline({
          headOid: HEAD_OID_MERGE,
          parentOids: [PARENT_OID_1, PARENT_OID_2],
          subject: 'Merge branch feat into main',
          body: 'Merge body',
          isMergeCommit: true,
        }),
    });

    expect(amendToggleRes.ok).toBe(true);
    expect(mock.cancelGeneration).toHaveBeenCalledTimes(1);
    expect(mock.cancelGeneration).toHaveBeenCalledWith(firstCall.request.requestId);
    expect(store.streamPhase).toBe('cancelled');
    expect(store.previewInvalidReason).toBe('amend_toggled');
    expect(store.canAdoptPreview).toBe(false);
    // 关键：direct 模式下临时 AI 文本绝不可污染 preAmendDraft 备份
    expect(store.preAmendDraft).toEqual({
      subject: 'normal: original user subject',
      body: 'normal: original user body',
    });
    expect(store.subject).toBe('Merge branch feat into main');

    // 旧流迟到帧全部丢弃
    firstCall.emit({
      kind: 'delta',
      requestId: firstCall.request.requestId,
      operationId: firstCall.request.operationId,
      seq: 2,
      chunk: 'LATE_NORMAL_POISON',
    });
    expect(store.subject).toBe('Merge branch feat into main');
    expect((await normalHandle.done).terminal).toBe('cancelled');

    // 3. Amend 模式下再次点击 AI 生成：必须使用 commitMode='amend' 与首父基准 PARENT_OID_1
    const amendAiHandle = controller.startGenerate();
    expect(amendAiHandle.started).toBe(true);
    expect(amendAiHandle.request?.commitMode).toBe('amend');
    expect(amendAiHandle.request?.baseOid).toBe(PARENT_OID_1);
    await flushMicrotasks();

    const secondCall = mock.getLastCall();
    secondCall.emit({
      kind: 'delta',
      requestId: secondCall.request.requestId,
      operationId: secondCall.request.operationId,
      seq: 1,
      chunk: 'feat(amend): generated against HEAD^1\n\nBody against first parent.',
    });
    expect(store.previewSubject).toBe('feat(amend): generated against HEAD^1');

    // 4. 在 Amend AI 流式中取消勾选 Amend：立即停止 AI（amend_toggled）并无损恢复最初普通原稿
    await store.setAmend(false);
    expect(mock.cancelGeneration).toHaveBeenCalledTimes(2);
    expect(mock.cancelGeneration).toHaveBeenCalledWith(secondCall.request.requestId);
    expect(store.amend).toBe(false);
    expect(store.previewInvalidReason).toBe('amend_toggled');
    expect(store.subject).toBe('normal: original user subject');
    expect(store.body).toBe('normal: original user body');
    expect((await amendAiHandle.done).terminal).toBe('cancelled');

    // 5. 回到普通模式再次生成：使用 commitMode='normal' 与 HEAD_OID_MERGE，完成后可正常采纳
    const thirdHandle = controller.startGenerate();
    expect(thirdHandle.started).toBe(true);
    expect(thirdHandle.request?.commitMode).toBe('normal');
    expect(thirdHandle.request?.baseOid).toBe(HEAD_OID_MERGE);
    await flushMicrotasks();

    const thirdCall = mock.getLastCall();
    thirdCall.emit({
      kind: 'delta',
      requestId: thirdCall.request.requestId,
      operationId: thirdCall.request.operationId,
      seq: 1,
      chunk: 'feat(normal): fresh normal subject',
    });
    thirdCall.emit({
      kind: 'completed',
      requestId: thirdCall.request.requestId,
      operationId: thirdCall.request.operationId,
      seq: 2,
      stateVersion: 10,
    });
    expect(store.canAdoptPreview).toBe(true);
    expect(store.adoptAiPreview()).toBe(true);
    expect(store.subject).toBe('feat(normal): fresh normal subject');
    expect(getActiveIpcChannelCount()).toBe(0);
  });

  it('根提交 Amend 模式下 AI 生成携带 baseOid=null（空树基准）并可正常完成采纳，HEAD 变化仍立即作废', async () => {
    const mock = createMockAiTransport();
    const store = createDraftStore({
      repoId: 'repo-11b3',
      indexVersion: 4,
      headOid: HEAD_OID_ROOT,
      aiTransport: mock.transport,
    });

    await store.setAmend(true, {
      baselineLoader: async () =>
        makeAmendBaseline({
          headOid: HEAD_OID_ROOT,
          parentOids: [],
          subject: 'init: root commit',
          body: '',
          isRootCommit: true,
        }),
    });

    const rootHandle = store.startAiGeneration({
      repoId: 'repo-11b3',
      indexVersion: 4,
    });
    expect(rootHandle.started).toBe(true);
    expect(rootHandle.request?.commitMode).toBe('amend');
    expect(rootHandle.request?.baseOid).toBeNull();
    await flushMicrotasks();

    const call = mock.getLastCall();
    call.emit({
      kind: 'delta',
      requestId: call.request.requestId,
      operationId: call.request.operationId,
      seq: 1,
      chunk: 'chore(init): refined root commit message',
    });
    call.emit({
      kind: 'completed',
      requestId: call.request.requestId,
      operationId: call.request.operationId,
      seq: 2,
      stateVersion: 10,
    });
    expect(store.canAdoptPreview).toBe(true);

    // 若 HEAD 发生外部漂移，即使根提交 baseOid 为 null，旧预览仍必须立即失效禁止采纳
    store.onHeadOidChanged(HEAD_OID_NEXT);
    expect(store.previewInvalidated).toBe(true);
    expect(store.previewInvalidReason).toBe('head_changed');
    expect(store.canAdoptPreview).toBe(false);
    expect(store.amendBaseline).toBeNull();
    expect(getActiveIpcChannelCount()).toBe(0);
  });
});

describe('11B.3 无 HEAD（Unborn）与不可 Amend 状态禁用与错误恢复（b04）', () => {
  it('Unborn HEAD 禁用 Amend 复选框并展示明确原因，setAmend(true) 拒绝且保留原稿；未开仓同样禁止', async () => {
    const unbornSnap = makeSnapshot({
      headKind: 'Unborn',
      headOid: null,
      headBranch: 'main',
    });
    const store = createDraftStore({
      repoId: 'repo-11b3',
      indexVersion: 4,
      headOid: null,
      headKind: 'Unborn',
      initialSubject: 'init: first commit draft',
    });

    expect(store.canAmendCurrentRepo).toBe(false);
    expect(store.amendDisabledReason).toContain('Unborn');
    expect(getAmendUnavailableReason({ headKind: 'Unborn' })).toContain('Unborn');

    const loader = vi.fn<AmendBaselineLoader>(async () => makeAmendBaseline());
    const res = await store.setAmend(true, { baselineLoader: loader });
    expect(res.ok).toBe(false);
    expect(res.amend).toBe(false);
    expect(res.error?.code).toBe('InvalidInput');
    expect(loader).not.toHaveBeenCalled();
    expect(store.subject).toBe('init: first commit draft');

    const html = render(Composer, {
      props: { store, snapshot: unbornSnap },
    }).body;
    expect(html).toMatch(/data-testid="composer-amend-checkbox"[^>]*disabled/);
    expect(html).toContain('data-testid="composer-amend-disabled-reason"');
    expect(html).toContain('Unborn');

    // 未开仓（repoId === null）也必须拒绝启用 Amend
    const emptyStore = createDraftStore(null);
    const noRepoRes = await emptyStore.setAmend(true, { baselineLoader: loader });
    expect(noRepoRes.ok).toBe(false);
    expect(noRepoRes.amend).toBe(false);
    expect(emptyStore.canAmendCurrentRepo).toBe(false);
  });

  it('后端返回 Unborn 错误或 canAmendMessageOnly=false（冲突/合并中）时自动回滚原稿并提示；条件恢复后解锁 Amend', async () => {
    const store = createDraftStore({
      repoId: 'repo-11b3',
      indexVersion: 4,
      headOid: HEAD_OID_NORMAL,
      initialSubject: 'keep my normal draft intact',
      initialBody: 'keep my normal body intact',
    });

    // 1. 后端返回 canAmendMessageOnly: false（例如正在 Merge / 存在冲突）
    const blockedRes = await store.setAmend(true, {
      baselineLoader: async () =>
        makeAmendBaseline({
          canAmendMessageOnly: false,
        }),
    });
    expect(blockedRes.ok).toBe(false);
    expect(blockedRes.amend).toBe(false);
    expect(blockedRes.baseline?.canAmend).toBe(false);
    expect(store.amend).toBe(false);
    expect(store.subject).toBe('keep my normal draft intact');
    expect(store.body).toBe('keep my normal body intact');
    expect(store.amendBaselineError).not.toBeNull();
    expect(store.canAmendCurrentRepo).toBe(false);

    const errHtml = render(Composer, {
      props: { store, snapshot: makeSnapshot() },
    }).body;
    expect(errHtml).toContain('data-testid="composer-amend-error"');
    expect(errHtml).toContain('原草稿已完整保留');

    // 2. 冲突/操作状态变更后同步干净快照 -> 自动清理陈旧不可 Amend 基准并解锁
    store.syncRepoMetadata(makeSnapshot({ conflictCount: 1 }));
    expect(store.canAmendCurrentRepo).toBe(false);
    store.syncRepoMetadata(makeSnapshot({ conflictCount: 0, operationKind: 'None' }));
    expect(store.canAmendCurrentRepo).toBe(true);
    expect(store.amendBaseline).toBeNull();
    expect(store.amendBaselineError).toBeNull();

    // 3. 后端抛出 Unborn InvalidInput（带待脱敏凭据字段）-> 自动标记 Unborn、脱敏错误并保留原稿
    const unbornErrRes = await store.setAmend(true, {
      baselineLoader: async () => {
        const err: CommandError = {
          code: 'InvalidInput',
          message: 'Cannot amend unborn HEAD; OPENAI_API_KEY=secret_leak_amend_01',
          retryable: false,
          details: null,
        };
        throw err;
      },
    });
    expect(unbornErrRes.ok).toBe(false);
    expect(unbornErrRes.amend).toBe(false);
    expect(unbornErrRes.error?.message).not.toContain('secret_leak_amend_01');
    expect(store.amendDisabledReason).toContain('Unborn');
    expect(store.subject).toBe('keep my normal draft intact');
  });
});

describe('11B.3 迟到 AmendBaseline 响应竞态防护、多仓槽位隔离与默认 IPC 契约（b04）', () => {
  it('迟到 AmendBaseline 响应在取消 Amend 后到达时静默丢弃（stale=true），绝不覆盖已恢复原稿', async () => {
    let resolveLate!: (resp: AmendBaselineResponse) => void;
    const loader: AmendBaselineLoader = () =>
      new Promise<AmendBaselineResponse>((resolve) => {
        resolveLate = resolve;
      });

    const store = createDraftStore({
      repoId: 'repo-a',
      indexVersion: 2,
      headOid: HEAD_OID_NORMAL,
      initialSubject: 'repo-a normal subject',
      initialBody: 'repo-a normal body',
    });

    const pendingEnable = store.setAmend(true, { baselineLoader: loader });
    expect(store.amend).toBe(true);
    expect(store.amendBaselineLoading).toBe(true);

    // 响应尚未到达即取消 Amend
    await store.setAmend(false);
    expect(store.amend).toBe(false);
    expect(store.amendBaselineLoading).toBe(false);
    expect(store.subject).toBe('repo-a normal subject');

    // 迟到响应终于到达 -> 必须丢弃
    resolveLate(
      makeAmendBaseline({
        repoId: 'repo-a',
        subject: 'LATE_AMEND_SUBJECT_POISON',
        body: 'LATE_AMEND_BODY_POISON',
      }),
    );

    const lateRes = await pendingEnable;
    expect(lateRes.ok).toBe(false);
    expect(lateRes.stale).toBe(true);
    expect(store.amend).toBe(false);
    expect(store.amendBaseline).toBeNull();
    expect(store.subject).toBe('repo-a normal subject');
    expect(store.body).toBe('repo-a normal body');
  });

  it('迟到 AmendBaseline 响应在切仓 A->B 后到达、或 HEAD OID 不匹配、或旧序号乱序返回时一律丢弃，且多仓槽独立隔离', async () => {
    // 1. 切仓 A -> B 期间 A 的迟到响应绝不污染 B
    let resolveRepoA!: (resp: AmendBaselineResponse) => void;
    const store = createDraftStore({
      repoId: 'repo-a',
      indexVersion: 2,
      headOid: HEAD_OID_NORMAL,
      initialSubject: 'repo-a draft',
    });

    const pendingA = store.setAmend(true, {
      baselineLoader: () =>
        new Promise<AmendBaselineResponse>((resolve) => {
          resolveRepoA = resolve;
        }),
    });

    store.resetForRepoSwitch('repo-b', 1, HEAD_OID_NEXT);
    store.setSubject('repo-b clean draft');
    expect(store.amend).toBe(false);
    expect(store.amendBaselineLoading).toBe(false);

    resolveRepoA(
      makeAmendBaseline({
        repoId: 'repo-a',
        subject: 'REPO_A_LATE_POISON',
      }),
    );
    const staleA = await pendingA;
    expect(staleA.ok).toBe(false);
    expect(staleA.stale).toBe(true);
    expect(store.repoId).toBe('repo-b');
    expect(store.amend).toBe(false);
    expect(store.subject).toBe('repo-b clean draft');

    // 2. 响应携带不匹配的 headOid -> 判定 stale 丢弃
    const mismatchStore = createDraftStore({
      repoId: 'repo-c',
      indexVersion: 3,
      headOid: HEAD_OID_NORMAL,
      initialSubject: 'repo-c normal draft',
    });
    const mismatchRes = await mismatchStore.setAmend(true, {
      baselineLoader: async () =>
        makeAmendBaseline({
          repoId: 'repo-c',
          headOid: HEAD_OID_NEXT,
          subject: 'WRONG_HEAD_BASELINE',
        }),
    });
    expect(mismatchRes.ok).toBe(false);
    expect(mismatchRes.stale).toBe(true);
    expect(mismatchStore.amendBaselineLoading).toBe(false);
    expect(mismatchStore.amendBaseline).toBeNull();
    expect(mismatchStore.subject).toBe('repo-c normal draft');

    // 3. 重叠请求序号乱序返回：先发 req1，再 forceReload 发 req2；req2 先到、req1 后到 -> 仅保留 req2
    let resolveFirst!: (resp: AmendBaselineResponse) => void;
    let resolveSecond!: (resp: AmendBaselineResponse) => void;
    let callIdx = 0;
    const overlappingLoader: AmendBaselineLoader = () =>
      new Promise<AmendBaselineResponse>((resolve) => {
        callIdx += 1;
        if (callIdx === 1) {
          resolveFirst = resolve;
        } else {
          resolveSecond = resolve;
        }
      });

    const seqStore = createDraftStore({
      repoId: 'repo-seq',
      indexVersion: 1,
      headOid: HEAD_OID_NORMAL,
      initialSubject: 'seq normal draft',
    });
    const req1 = seqStore.setAmend(true, { baselineLoader: overlappingLoader });
    const req2 = seqStore.setAmend(true, {
      baselineLoader: overlappingLoader,
      forceReload: true,
    });

    resolveSecond(
      makeAmendBaseline({
        repoId: 'repo-seq',
        subject: 'fresh req2 subject',
        body: 'fresh req2 body',
      }),
    );
    const res2 = await req2;
    expect(res2.ok).toBe(true);
    expect(seqStore.subject).toBe('fresh req2 subject');

    resolveFirst(
      makeAmendBaseline({
        repoId: 'repo-seq',
        subject: 'stale req1 subject',
        body: 'stale req1 body',
      }),
    );
    const res1 = await req1;
    expect(res1.ok).toBe(false);
    expect(res1.stale).toBe(true);
    expect(seqStore.subject).toBe('fresh req2 subject');

    // 4. 多仓槽位独立隔离 A -> B -> A 保留各自 Amend 基准与可逆原稿备份
    const isoStore = createDraftStore({
      repoId: 'repo-iso-a',
      indexVersion: 1,
      headOid: HEAD_OID_NORMAL,
      initialSubject: 'iso-a normal',
    });
    await isoStore.setAmend(true, {
      baselineLoader: async () =>
        makeAmendBaseline({
          repoId: 'repo-iso-a',
          subject: 'iso-a head subject',
          isPushedToUpstream: true,
          upstreamRef: 'refs/remotes/origin/main',
        }),
    });

    isoStore.resetForRepoSwitch('repo-iso-b', 1, HEAD_OID_NEXT);
    expect(isoStore.amend).toBe(false);
    expect(isoStore.amendBaseline).toBeNull();
    isoStore.setSubject('iso-b normal');

    isoStore.resetForRepoSwitch('repo-iso-a', 1, HEAD_OID_NORMAL);
    expect(isoStore.amend).toBe(true);
    expect(isoStore.subject).toBe('iso-a head subject');
    expect(isoStore.amendBaseline?.isPushedToUpstream).toBe(true);
    expect(isoStore.preAmendDraft?.subject).toBe('iso-a normal');

    await isoStore.setAmend(false);
    expect(isoStore.subject).toBe('iso-a normal');
  });

  it('默认 IPC 适配器链路调用冻结命令 repo_get_amend_baseline 并透传 { request: { repoId } }', async () => {
    const invoked: Array<{ command: string; args?: Record<string, unknown> }> = [];
    setIpcTransportAdapter({
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        invoked.push({ command, args });
        if (command === IPC_COMMANDS.REPO_GET_AMEND_BASELINE) {
          const req = args?.request as AmendBaselineRequest | undefined;
          return makeAmendBaseline({
            repoId: req?.repoId ?? 'missing',
            subject: 'loaded via frozen IPC',
            body: 'ipc body',
          }) as T;
        }
        throw new Error(`Unexpected command: ${command}`);
      },
    });

    try {
      const store = createDraftStore({
        repoId: 'repo-ipc',
        indexVersion: 4,
        headOid: HEAD_OID_NORMAL,
        initialSubject: 'normal before ipc',
      });
      const res = await store.setAmend(true);
      expect(res.ok).toBe(true);
      expect(store.subject).toBe('loaded via frozen IPC');
      expect(invoked).toEqual([
        {
          command: IPC_COMMANDS.REPO_GET_AMEND_BASELINE,
          args: { request: { repoId: 'repo-ipc' } },
        },
      ]);
    } finally {
      setIpcTransportAdapter(null);
    }
  });
});

describe('11B.3 静态红线与设计约束自查', () => {
  it('draft.svelte.ts、Composer.svelte 与 11B.3.test.ts 严守零双重强转、零调试日志/TS 忽略、零非法 Tauri 导入及样式 Token 约束', () => {
    const draftSrc = fs.readFileSync(
      path.join(REPO_ROOT, 'src/stores/draft.svelte.ts'),
      'utf8',
    );
    const composerSrc = fs.readFileSync(
      path.join(REPO_ROOT, 'src/components/working-copy/Composer.svelte'),
      'utf8',
    );
    const testSrc = fs.readFileSync(
      path.join(REPO_ROOT, 'tests/unit/11B.3.test.ts'),
      'utf8',
    );

    const forbiddenCastPattern = new RegExp(['\\bas', 'unknown', 'as\\b'].join('\\s+'));
    const forbiddenConsolePattern = new RegExp(
      ['\\bconsole\\.(?:log', 'debug)\\s*\\('].join('|'),
    );
    const forbiddenTsDirectivePattern = new RegExp(
      ['@ts-(?:ignore', 'nocheck)\\b'].join('|'),
    );
    const forbiddenTauriImportPattern = new RegExp(['@tauri-apps', 'api'].join('/'));

    for (const src of [draftSrc, composerSrc, testSrc]) {
      expect(src).not.toMatch(forbiddenCastPattern);
      expect(src).not.toMatch(forbiddenTauriImportPattern);
    }
    for (const src of [draftSrc, composerSrc]) {
      expect(src).not.toMatch(forbiddenConsolePattern);
      expect(src).not.toMatch(forbiddenTsDirectivePattern);
    }

    // Composer 严禁 maxlength 截断且 <style> 严禁硬编码 px/em/rem 或裸色值
    expect(composerSrc).not.toMatch(/\bmaxlength\s*=/i);
    const styleMatch = /<style[^>]*>([\s\S]*?)<\/style>/i.exec(composerSrc);
    expect(styleMatch).not.toBeNull();
    const styleBody = (styleMatch?.[1] ?? '').replace(/\/\*[\s\S]*?\*\//g, '');
    expect(styleBody).not.toMatch(/\b\d+(?:\.\d+)?(?:px|em|rem)\b/);
    expect(styleBody).not.toMatch(/#[0-9a-fA-F]{3,8}\b/);
    expect(styleBody).not.toMatch(/\brgba?\s*\(/i);
  });
});

// ============================================================================
// 波次 11B R2 确定性回归测试：R1-P1-01 / R1-P1-02 / 6.3⑤ / R1-P2-05
// ============================================================================

/** 构造纯内存引用树快照，用于测试 HEAD OID 不变但远端/自定义跟踪引用变化的重验逻辑 */
function makeRefTreeSnapshot(
  overrides: Partial<RefTreeSnapshot> = {},
): RefTreeSnapshot {
  const defaultLocal: RefEntry = {
    fullName: 'refs/heads/main',
    shortName: 'main',
    kind: 'LocalBranch',
    targetOid: HEAD_OID_NORMAL,
    isHead: true,
    upstreamFullName: 'refs/remotes/origin/main',
    aheadBehind: { ahead: 1, behind: 0, diverged: false },
    remoteName: null,
  };
  const defaultRemote: RefEntry = {
    fullName: 'refs/remotes/origin/main',
    shortName: 'origin/main',
    kind: 'RemoteBranch',
    targetOid: PARENT_OID_1,
    isHead: false,
    upstreamFullName: null,
    aheadBehind: null,
    remoteName: 'origin',
  };
  return {
    repoId: 'repo-11b3',
    stateVersion: 10,
    headRef: 'refs/heads/main',
    headOid: HEAD_OID_NORMAL,
    dirty: false,
    lastFetchTimestampMs: 1_700_000_000_000,
    localBranches: [defaultLocal],
    remoteBranches: [defaultRemote],
    tags: [],
    ...overrides,
  };
}

describe('11B.3 R2 回归：HEAD 变化后未经重新确认禁止 Amend 提交与 AI 生成（R1-P1-01）', () => {
  it('HEAD A 回填后变为 HEAD B，保留用户手改并阻止提交与 AI 生成，显式确认后才以新 HEAD B 基准放行', async () => {
    let currentHead = HEAD_OID_NORMAL;
    const loader: AmendBaselineLoader = async ({ repoId }) => {
      if (currentHead === HEAD_OID_NORMAL) {
        return makeAmendBaseline({
          repoId,
          headOid: HEAD_OID_NORMAL,
          parentOids: [PARENT_OID_1],
          subject: 'feat(head-a): original head A',
          body: 'head A body',
        });
      }
      return makeAmendBaseline({
        repoId,
        stateVersion: 11,
        headOid: HEAD_OID_NEXT,
        parentOids: [PARENT_OID_2],
        subject: 'feat(head-b): new head B',
        body: 'head B body',
      });
    };

    const store = createDraftStore({
      repoId: 'repo-p1-01',
      indexVersion: 4,
      headOid: HEAD_OID_NORMAL,
      initialSubject: 'normal draft before amend',
      initialBody: 'normal body before amend',
    });

    // 1. HEAD A 下开启 Amend 并微调说明
    const enableRes = await store.setAmend(true, { baselineLoader: loader });
    expect(enableRes.ok).toBe(true);
    expect(store.isAmendBaselineReady).toBe(true);
    store.setSubject('feat(head-a): user edited message');
    store.setBody('user edited amend body');

    // 2. 外部操作导致 HEAD 从 A 漂移为 B -> 保留用户编辑，自动重拉新基准，但未经确认严禁提交或 AI 生成
    currentHead = HEAD_OID_NEXT;
    const snapB = makeSnapshot({
      repoId: 'repo-p1-01',
      stateVersion: 11,
      indexVersion: 4,
      headOid: HEAD_OID_NEXT,
    });
    store.syncRepoSnapshot(snapB);
    expect(store.amendBaseline).toBeNull();
    expect(store.amendTargetConfirmationRequired).toBe(true);
    expect(store.amendDriftedFromHeadOid).toBe(HEAD_OID_NORMAL);
    expect(store.isAmendBaselineReady).toBe(false);
    expect(store.subject).toBe('feat(head-a): user edited message');
    expect(store.body).toBe('user edited amend body');

    // 等待自动重拉 HEAD B 基准完成：基准虽已加载为 HEAD B，但尚未经用户显式确认，仍必须禁止提交与 AI 生成
    await flushMicrotasks(8);
    expect(store.amendBaseline?.headOid).toBe(HEAD_OID_NEXT);
    expect(store.amendTargetConfirmationRequired).toBe(true);
    expect(store.isAmendBaselineReady).toBe(false);
    expect(store.isAmendBaselineReadyFor(snapB)).toBe(false);
    expect(store.amendNotReadyReason).not.toBeNull();
    expect(store.subject).toBe('feat(head-a): user edited message');
    expect(store.body).toBe('user edited amend body');

    const commitExecutor = vi.fn(async (_req: CommitRequest) =>
      makeSnapshot({
        repoId: 'repo-p1-01',
        stateVersion: 12,
        indexVersion: 5,
        headOid: '9999999999999999999999999999999999999999',
      }),
    );
    const blockedCommit = await store.commit(
      {
        repoId: 'repo-p1-01',
        stateVersion: 11,
        indexVersion: 4,
        expectedHeadOid: HEAD_OID_NEXT,
      },
      commitExecutor,
    );
    expect(blockedCommit.ok).toBe(false);
    expect(blockedCommit.error?.code).toBe('StaleState');
    expect(commitExecutor).not.toHaveBeenCalled();

    const aiMock = createMockAiTransport();
    const blockedAi = store.startAiGeneration(
      {
        repoId: 'repo-p1-01',
        indexVersion: 4,
        baseOid: store.resolveAiBaseOid(HEAD_OID_NEXT),
        commitMode: 'amend',
      },
      { transport: aiMock.transport },
    );
    expect(blockedAi.started).toBe(false);
    expect(blockedAi.skipReason).toBe('amend_baseline_not_ready');
    expect(aiMock.calls).toHaveLength(0);

    const aiCtrl = createAiControlsController({
      getStore: () => store,
      getActions: () => null,
      getSnapshot: () => snapB,
      getAiConfigured: () => true,
      getTransport: () => aiMock.transport,
    });
    expect(aiCtrl.canStartGenerate).toBe(false);
    expect(aiCtrl.generateDisabledReason).not.toBeNull();

    // Composer 渲染 HEAD 漂移确认提示且禁用提交按钮
    const driftHtml = render(Composer, {
      props: {
        store,
        snapshot: snapB,
      },
    }).body;
    expect(driftHtml).toContain('data-testid="composer-amend-drift-banner"');
    expect(driftHtml).toContain('data-amend-ready="false"');
    expect(driftHtml).toContain('data-amend-confirmation-required="true"');
    expect(driftHtml).toMatch(/data-testid="composer-commit-button"[^>]*disabled/);

    // 3. 用户显式确认目标（保留当前手改说明）后，提交与 AI 生成均以 HEAD B 基准放行
    expect(store.confirmAmendTarget({ applyBaselineMessage: false })).toBe(true);
    expect(store.amendTargetConfirmationRequired).toBe(false);
    expect(store.isAmendBaselineReady).toBe(true);
    expect(store.isAmendBaselineReadyFor(snapB)).toBe(true);
    expect(store.subject).toBe('feat(head-a): user edited message');
    expect(aiCtrl.canStartGenerate).toBe(true);

    const aiHandle = store.startAiGeneration(
      {
        repoId: 'repo-p1-01',
        indexVersion: 4,
        baseOid: store.resolveAiBaseOid(HEAD_OID_NEXT),
        commitMode: 'amend',
      },
      { transport: aiMock.transport },
    );
    expect(aiHandle.started).toBe(true);
    await flushMicrotasks(6);
    expect(aiMock.calls).toHaveLength(1);
    expect(aiMock.calls[0].request.commitMode).toBe('amend');
    expect(aiMock.calls[0].request.baseOid).toBe(PARENT_OID_2);
    await store.stopAiGeneration('user_cancel');

    const okCommit = await store.commit(
      {
        repoId: 'repo-p1-01',
        stateVersion: 11,
        indexVersion: 4,
        expectedHeadOid: HEAD_OID_NEXT,
      },
      commitExecutor,
    );
    expect(okCommit.ok).toBe(true);
    expect(commitExecutor).toHaveBeenCalledTimes(1);
    expect(commitExecutor.mock.calls[0][0].amend).toBe(true);
    expect(commitExecutor.mock.calls[0][0].subject).toBe('feat(head-a): user edited message');
    expect(getActiveIpcChannelCount()).toBe(0);
  });

  it('切仓 A -> B 再返回原仓 A 时 HEAD 已改变，保留用户手改并阻止静默 Amend；基准请求途中 HEAD 从 A 变为 B 时丢弃旧响应并要求确认', async () => {
    // 1. 切仓 A -> B -> 返回 A（HEAD 从 HEAD_OID_NORMAL 变为 HEAD_OID_NEXT）
    const store = createDraftStore({
      repoId: 'repo-switch-a',
      indexVersion: 2,
      headOid: HEAD_OID_NORMAL,
      initialSubject: 'repo-a normal',
    });

    let repoAHead = HEAD_OID_NORMAL;
    const repoALoader: AmendBaselineLoader = async ({ repoId }) =>
      makeAmendBaseline({
        repoId,
        headOid: repoAHead,
        parentOids: [repoAHead === HEAD_OID_NORMAL ? PARENT_OID_1 : PARENT_OID_2],
        subject: repoAHead === HEAD_OID_NORMAL ? 'repo-a head A' : 'repo-a head B',
        body: repoAHead === HEAD_OID_NORMAL ? 'body A' : 'body B',
      });

    await store.setAmend(true, { baselineLoader: repoALoader });
    store.setSubject('repo-a edited amend subject');

    store.resetForRepoSwitch('repo-switch-b', 1, HEAD_OID_MERGE);
    expect(store.repoId).toBe('repo-switch-b');
    expect(store.amend).toBe(false);

    // 外部操作已移动 repo-switch-a 的 HEAD 到 HEAD_OID_NEXT，现在切回 repo-switch-a
    repoAHead = HEAD_OID_NEXT;
    store.resetForRepoSwitch('repo-switch-a', 3, HEAD_OID_NEXT);
    expect(store.amend).toBe(true);
    expect(store.subject).toBe('repo-a edited amend subject');
    expect(store.amendBaseline).toBeNull();
    expect(store.amendTargetConfirmationRequired).toBe(true);
    expect(store.isAmendBaselineReady).toBe(false);

    await flushMicrotasks(8);
    expect(store.amendBaseline?.headOid).toBe(HEAD_OID_NEXT);
    expect(store.amendTargetConfirmationRequired).toBe(true);
    expect(store.isAmendBaselineReady).toBe(false);

    const commitSpy = vi.fn(async (_req: CommitRequest) =>
      makeSnapshot({
        repoId: 'repo-switch-a',
        stateVersion: 11,
        indexVersion: 4,
        headOid: '8888888888888888888888888888888888888888',
      }),
    );
    const rejected = await store.commit(
      {
        repoId: 'repo-switch-a',
        stateVersion: 10,
        indexVersion: 3,
        expectedHeadOid: HEAD_OID_NEXT,
      },
      commitSpy,
    );
    expect(rejected.ok).toBe(false);
    expect(rejected.error?.code).toBe('StaleState');
    expect(commitSpy).not.toHaveBeenCalled();

    // 确认并采用新 HEAD B 说明后即可正常提交
    expect(store.confirmAmendTarget({ applyBaselineMessage: true })).toBe(true);
    expect(store.subject).toBe('repo-a head B');
    expect(store.body).toBe('body B');
    expect(store.isAmendBaselineReady).toBe(true);

    // 2. 基准请求在途期间 HEAD 从 A 变为 B：迟到的 HEAD A 响应必须丢弃，且 HEAD B 加载后仍需显式确认
    let resolveInFlightA!: (resp: AmendBaselineResponse) => void;
    let resolveInFlightB!: (resp: AmendBaselineResponse) => void;
    let loadSeq = 0;
    const inflightLoader: AmendBaselineLoader = () =>
      new Promise<AmendBaselineResponse>((resolve) => {
        loadSeq += 1;
        if (loadSeq === 1) {
          resolveInFlightA = resolve;
        } else {
          resolveInFlightB = resolve;
        }
      });

    const raceStore = createDraftStore({
      repoId: 'repo-head-race',
      indexVersion: 2,
      headOid: HEAD_OID_NORMAL,
      initialSubject: 'normal before race',
    });

    const enableA = raceStore.setAmend(true, { baselineLoader: inflightLoader });
    expect(loadSeq).toBe(1);
    raceStore.setSubject('typed during head A load');

    // HEAD A 基准仍在途时，HEAD 漂移为 B -> 触发第 2 次加载 HEAD B
    raceStore.onHeadOidChanged(HEAD_OID_NEXT);
    expect(loadSeq).toBe(2);
    expect(raceStore.amendTargetConfirmationRequired).toBe(true);
    expect(raceStore.subject).toBe('typed during head A load');

    // 迟到的 HEAD A 响应返回 -> 必须判定 stale 丢弃
    resolveInFlightA(
      makeAmendBaseline({
        repoId: 'repo-head-race',
        headOid: HEAD_OID_NORMAL,
        subject: 'STALE_HEAD_A_SUBJECT',
        body: 'STALE_HEAD_A_BODY',
      }),
    );
    const resA = await enableA;
    expect(resA.ok).toBe(false);
    expect(resA.stale).toBe(true);
    expect(raceStore.amendBaseline).toBeNull();
    expect(raceStore.subject).toBe('typed during head A load');

    // HEAD B 基准返回 -> 写入基准但不覆盖用户编辑，且仍等待用户显式确认
    resolveInFlightB(
      makeAmendBaseline({
        repoId: 'repo-head-race',
        headOid: HEAD_OID_NEXT,
        parentOids: [PARENT_OID_2],
        subject: 'HEAD_B_SUBJECT',
        body: 'HEAD_B_BODY',
      }),
    );
    await flushMicrotasks(8);
    expect(raceStore.amendBaseline?.headOid).toBe(HEAD_OID_NEXT);
    expect(raceStore.subject).toBe('typed during head A load');
    expect(raceStore.amendTargetConfirmationRequired).toBe(true);
    expect(raceStore.isAmendBaselineReady).toBe(false);
  });
});

describe('11B.3 R2 回归：Amend 基准加载期间按字段追踪，不丢稿、不混稿（R1-P1-02）', () => {
  it('加载期间仅改标题成功时正确回填 HEAD 正文（不混入普通草稿正文），仅改正文成功时正确回填 HEAD 标题', async () => {
    // 1. 仅改标题 -> 成功加载后保留新标题、正文回填 HEAD 正文，取消 Amend 恢复完整普通原稿
    let resolveOnlySubject!: (resp: AmendBaselineResponse) => void;
    const storeA = createDraftStore({
      repoId: 'repo-p1-02-a',
      indexVersion: 1,
      headOid: HEAD_OID_NORMAL,
      initialSubject: 'normal subject A',
      initialBody: 'normal body A (must NOT leak into amend)',
    });

    const loadA = storeA.setAmend(true, {
      baselineLoader: () =>
        new Promise<AmendBaselineResponse>((resolve) => {
          resolveOnlySubject = resolve;
        }),
    });
    storeA.setSubject('user edited amend subject only');

    resolveOnlySubject(
      makeAmendBaseline({
        repoId: 'repo-p1-02-a',
        subject: 'HEAD subject A',
        body: 'HEAD body A',
      }),
    );
    const resA = await loadA;
    expect(resA.ok).toBe(true);
    expect(storeA.subject).toBe('user edited amend subject only');
    expect(storeA.body).toBe('HEAD body A');

    await storeA.setAmend(false);
    expect(storeA.subject).toBe('normal subject A');
    expect(storeA.body).toBe('normal body A (must NOT leak into amend)');

    // 2. 仅改正文 -> 成功加载后标题回填 HEAD 标题、保留新正文，取消 Amend 恢复完整普通原稿
    let resolveOnlyBody!: (resp: AmendBaselineResponse) => void;
    const storeB = createDraftStore({
      repoId: 'repo-p1-02-b',
      indexVersion: 1,
      headOid: HEAD_OID_NORMAL,
      initialSubject: 'normal subject B (must NOT leak into amend)',
      initialBody: 'normal body B',
    });

    const loadB = storeB.setAmend(true, {
      baselineLoader: () =>
        new Promise<AmendBaselineResponse>((resolve) => {
          resolveOnlyBody = resolve;
        }),
    });
    storeB.setBody('user edited amend body only');

    resolveOnlyBody(
      makeAmendBaseline({
        repoId: 'repo-p1-02-b',
        subject: 'HEAD subject B',
        body: 'HEAD body B',
      }),
    );
    const resB = await loadB;
    expect(resB.ok).toBe(true);
    expect(storeB.subject).toBe('HEAD subject B');
    expect(storeB.body).toBe('user edited amend body only');

    await storeB.setAmend(false);
    expect(storeB.subject).toBe('normal subject B (must NOT leak into amend)');
    expect(storeB.body).toBe('normal body B');
  });

  it('基准加载期间用户编辑标题或正文后加载失败，退出 Amend 并完整保留加载期间的新编辑不丢稿', async () => {
    // 1. 加载期间同时编辑标题与正文，随后 IPC 失败
    let rejectBoth!: (err: unknown) => void;
    const storeBoth = createDraftStore({
      repoId: 'repo-p1-02-fail-both',
      indexVersion: 1,
      headOid: HEAD_OID_NORMAL,
      initialSubject: 'old normal subject',
      initialBody: 'old normal body',
    });

    const loadBoth = storeBoth.setAmend(true, {
      baselineLoader: () =>
        new Promise<AmendBaselineResponse>((_resolve, reject) => {
          rejectBoth = reject;
        }),
    });
    storeBoth.setSubject('brand new subject typed during load');
    storeBoth.setBody('brand new body typed during load');

    rejectBoth({
      code: 'GitCliFailed',
      message: '读取 HEAD 基准失败',
      retryable: true,
      details: null,
    });
    const resBoth = await loadBoth;
    expect(resBoth.ok).toBe(false);
    expect(storeBoth.amend).toBe(false);
    expect(storeBoth.amendBaselineError).not.toBeNull();
    expect(storeBoth.subject).toBe('brand new subject typed during load');
    expect(storeBoth.body).toBe('brand new body typed during load');

    // 2. 加载期间仅编辑标题（未改正文），随后返回不可 Amend（如冲突态）-> 保留新标题，未改正文保持原普通正文
    let resolveBlocked!: (resp: AmendBaselineResponse) => void;
    const storeSingle = createDraftStore({
      repoId: 'repo-p1-02-fail-single',
      indexVersion: 1,
      headOid: HEAD_OID_NORMAL,
      initialSubject: 'old normal subject single',
      initialBody: 'old normal body single',
    });

    const loadSingle = storeSingle.setAmend(true, {
      baselineLoader: () =>
        new Promise<AmendBaselineResponse>((resolve) => {
          resolveBlocked = resolve;
        }),
    });
    storeSingle.setSubject('edited subject before blocked baseline');

    resolveBlocked(
      makeAmendBaseline({
        repoId: 'repo-p1-02-fail-single',
        canAmendMessageOnly: false,
      }),
    );
    const resSingle = await loadSingle;
    expect(resSingle.ok).toBe(false);
    expect(storeSingle.amend).toBe(false);
    expect(storeSingle.subject).toBe('edited subject before blocked baseline');
    expect(storeSingle.body).toBe('old normal body single');
  });
});

describe('11B.3 R2 回归：真实挂载 Composer 切换 Amend 中止底层流式请求并切换后续生成基准（6.3⑤）', () => {
  it('流式 AI 生成进行中勾选 Amend 复选框会真实 abort 底层流式请求，且下一次生成严格使用 Amend 新基准', async () => {
    const streamAttempts: Array<{
      request: AiGenerateCommitRequest;
      abortController: AbortController;
      channel: IpcChannelLike<IpcStreamFrame>;
      resolveInvoke: () => void;
    }> = [];

    const transport: AiGenerationTransport = {
      createChannel: (onMessage, binding) =>
        createIpcChannel<IpcStreamFrame>(onMessage, binding),
      generateCommitMessage: (request, channel) => {
        const abortController = new AbortController();
        let resolveInvoke!: () => void;
        const promise = new Promise<void>((resolve) => {
          resolveInvoke = resolve;
        });
        streamAttempts.push({ request, abortController, channel, resolveInvoke });
        return promise;
      },
      cancelGeneration: (requestId) => {
        const found = streamAttempts.find((item) => item.request.requestId === requestId);
        found?.abortController.abort();
      },
    };

    const store = createDraftStore({
      repoId: 'repo-ui-stream-abort',
      indexVersion: 5,
      headOid: HEAD_OID_NORMAL,
      initialSubject: 'initial normal draft',
      initialBody: 'initial normal body',
    });
    const snapshot = makeSnapshot({
      repoId: 'repo-ui-stream-abort',
      stateVersion: 12,
      indexVersion: 5,
      headOid: HEAD_OID_NORMAL,
    });
    const baselineLoader: AmendBaselineLoader = async ({ repoId }) =>
      makeAmendBaseline({
        repoId,
        stateVersion: 12,
        indexVersion: 5,
        headOid: HEAD_OID_NORMAL,
        parentOids: [PARENT_OID_1],
        subject: 'feat(prev): previous head commit',
        body: 'previous head body',
      });

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const root = host.createHostRoot();
    const aiSlotRoot = host.renderer.createElement('div');
    const composerSlotRoot = host.renderer.createElement('div');
    host.renderer.insert(root, aiSlotRoot, null);
    host.renderer.insert(root, composerSlotRoot, null);
    let mountedAiControls: Record<string, unknown> | null = null;
    let mountedComposer: Record<string, unknown> | null = null;

    try {
      const ClientAiControls = await compileClientSvelteComponent<Record<string, unknown>>(
        'src/components/working-copy/AiControls.svelte',
        host.renderer,
      );
      const ClientComposer = await compileClientSvelteComponent<Record<string, unknown>>(
        'src/components/working-copy/Composer.svelte',
        host.renderer,
      );
      // 严格复现 App.svelte 真实组件树：AiControls 与 Composer 并列挂载并共享同一 DraftStore
      mountedAiControls = mount(ClientAiControls, {
        target: aiSlotRoot,
        renderer: host.renderer,
        props: {
          store,
          actions: null,
          snapshot,
          aiConfigured: true,
          transport,
          disableLocalShortcutListener: true,
        },
      });
      mountedComposer = mount(ClientComposer, {
        target: composerSlotRoot,
        renderer: host.renderer,
        props: {
          store,
          snapshot,
          amendBaselineLoader: baselineLoader,
        },
      });
      flushSync();
      await flushMicrotasks(6);
      flushSync();

      // 1. 正常模式点击 AI 生成按钮启动流式请求
      const generateBtn = host.findByTestId(root, 'ai-controls-generate-button');
      expect(generateBtn).not.toBeNull();
      host.dispatchEvent(generateBtn!, 'click');
      await flushMicrotasks(8);
      flushSync();

      expect(streamAttempts).toHaveLength(1);
      expect(streamAttempts[0].request.commitMode).toBe('normal');
      expect(streamAttempts[0].request.baseOid).toBe(HEAD_OID_NORMAL);
      expect(streamAttempts[0].abortController.signal.aborted).toBe(false);
      expect(store.isGenerating).toBe(true);

      // 2. 在流式生成途中勾选真实 DOM 上的 Amend 复选框 -> 底层 AbortController 立即 abort，迟到帧被丢弃
      const amendCheckbox = host.findByTestId(root, 'composer-amend-checkbox');
      expect(amendCheckbox).not.toBeNull();
      amendCheckbox!.checked = true;
      host.dispatchEvent(amendCheckbox!, 'change');
      await flushMicrotasks(12);
      flushSync();

      expect(streamAttempts[0].abortController.signal.aborted).toBe(true);
      expect(store.amend).toBe(true);
      expect(store.isAmendBaselineReady).toBe(true);
      expect(store.subject).toBe('feat(prev): previous head commit');

      // 注入旧流式请求的迟到帧与终结 -> 绝不污染已加载的 Amend 稿
      streamAttempts[0].channel.emitLocal?.({
        kind: 'delta',
        requestId: streamAttempts[0].request.requestId,
        operationId: streamAttempts[0].request.operationId,
        seq: 1,
        chunk: 'POISON_STALE_NORMAL_STREAM',
      });
      streamAttempts[0].resolveInvoke();
      await flushMicrotasks(6);
      flushSync();
      expect(store.subject).toBe('feat(prev): previous head commit');

      // 3. 点击重新生成按钮 -> 新流式请求必须携带 commitMode='amend' 与 HEAD 父提交 baseOid=PARENT_OID_1
      const regenBtn =
        host.findByTestId(root, 'ai-controls-regenerate-button') ??
        host.findByTestId(root, 'ai-controls-generate-button');
      expect(regenBtn).not.toBeNull();
      host.dispatchEvent(regenBtn!, 'click');
      await flushMicrotasks(8);
      flushSync();

      expect(streamAttempts).toHaveLength(2);
      expect(streamAttempts[1].request.commitMode).toBe('amend');
      expect(streamAttempts[1].request.baseOid).toBe(PARENT_OID_1);
      expect(streamAttempts[1].abortController.signal.aborted).toBe(false);

      // 正常完成第 2 轮流式生成并验证零 Channel 泄漏
      streamAttempts[1].channel.emitLocal?.({
        kind: 'delta',
        requestId: streamAttempts[1].request.requestId,
        operationId: streamAttempts[1].request.operationId,
        seq: 1,
        chunk: 'feat(prev): refined amend subject\n\nrefined amend body',
      });
      streamAttempts[1].channel.emitLocal?.({
        kind: 'completed',
        requestId: streamAttempts[1].request.requestId,
        operationId: streamAttempts[1].request.operationId,
        seq: 2,
        stateVersion: 12,
      });
      streamAttempts[1].resolveInvoke();
      await flushMicrotasks(8);
      flushSync();

      expect(store.previewSubject).toBe('feat(prev): refined amend subject');
      expect(store.previewBody).toBe('refined amend body');
      expect(store.canAdoptPreview).toBe(true);
      expect(getActiveIpcChannelCount()).toBe(0);
    } finally {
      if (mountedComposer !== null) {
        unmount(mountedComposer);
      }
      if (mountedAiControls !== null) {
        unmount(mountedAiControls);
      }
      flushSync();
      restoreGlobals();
    }
  });
});

describe('11B.3 R2 回归：HEAD OID 不变时远端与自定义跟踪引用变更重验已推送风险（R1-P2-05）', () => {
  it('HEAD OID 未变但外部 Push/Fetch 更新 refs 后立即更新已推送风险，且不破坏用户草稿', async () => {
    let backendPushed = false;
    let backendUpstream: string | null = null;
    let loaderCalls = 0;
    const loader: AmendBaselineLoader = async ({ repoId }) => {
      loaderCalls += 1;
      return makeAmendBaseline({
        repoId,
        headOid: HEAD_OID_NORMAL,
        parentOids: [PARENT_OID_1],
        subject: 'feat(head): commit subject',
        body: 'commit body',
        isPushedToUpstream: backendPushed,
        upstreamRef: backendUpstream,
      });
    };

    const store = createDraftStore({
      repoId: 'repo-p2-05',
      indexVersion: 4,
      headOid: HEAD_OID_NORMAL,
      initialSubject: 'normal before amend',
    });

    await store.setAmend(true, { baselineLoader: loader });
    expect(loaderCalls).toBe(1);
    expect(store.amendBaseline?.isPushedToUpstream).toBe(false);
    expect(store.amendBaseline?.warningMessage).toBeNull();

    // 用户手改草稿
    store.setSubject('feat(head): user refined subject');
    store.setBody('user refined body');

    // HEAD OID 保持 HEAD_OID_NORMAL 不变，但外部 Push 后 refs 显示 origin/main 已包含 HEAD（ahead: 0）
    backendPushed = true;
    backendUpstream = 'refs/remotes/origin/main';
    const pushedRefs = makeRefTreeSnapshot({
      repoId: 'repo-p2-05',
      stateVersion: 11,
      headOid: HEAD_OID_NORMAL,
      localBranches: [
        {
          fullName: 'refs/heads/main',
          shortName: 'main',
          kind: 'LocalBranch',
          targetOid: HEAD_OID_NORMAL,
          isHead: true,
          upstreamFullName: 'refs/remotes/origin/main',
          aheadBehind: { ahead: 0, behind: 0, diverged: false },
          remoteName: null,
        },
      ],
      remoteBranches: [
        {
          fullName: 'refs/remotes/origin/main',
          shortName: 'origin/main',
          kind: 'RemoteBranch',
          targetOid: HEAD_OID_NORMAL,
          isHead: false,
          upstreamFullName: null,
          aheadBehind: null,
          remoteName: 'origin',
        },
      ],
    });

    const syncPushedRes = await store.syncRepoRefs(pushedRefs, { baselineLoader: loader });
    expect(syncPushedRes?.ok).toBe(true);
    expect(loaderCalls).toBe(2);
    expect(store.amendBaseline?.isPushedToUpstream).toBe(true);
    expect(store.amendBaseline?.upstreamRef).toBe('refs/remotes/origin/main');
    expect(store.amendBaseline?.warningMessage).toContain('origin/main');
    // 重验绝不覆盖用户编辑或破坏确认状态
    expect(store.subject).toBe('feat(head): user refined subject');
    expect(store.body).toBe('user refined body');
    expect(store.isAmendBaselineReady).toBe(true);

    // 若后续远端引用更新（如远端重置导致本地 ahead=1），HEAD OID 仍未变 -> 重新核实后清除已推送风险
    backendPushed = false;
    backendUpstream = null;
    const unpushedRefs = makeRefTreeSnapshot({
      repoId: 'repo-p2-05',
      stateVersion: 12,
      headOid: HEAD_OID_NORMAL,
    });
    const syncUnpushedRes = await store.syncRepoRefs(unpushedRefs, {
      baselineLoader: loader,
    });
    expect(syncUnpushedRes?.ok).toBe(true);
    expect(loaderCalls).toBe(3);
    expect(store.amendBaseline?.isPushedToUpstream).toBe(false);
    expect(store.amendBaseline?.warningMessage).toBeNull();
  });

  it('支持自定义非 refs/remotes/ 跟踪引用映射核实已推送风险，且不误报本地跟踪分支（refs/heads/）', async () => {
    // 1. 纯评估器：自定义跟踪命名空间 refs/custom-remotes/upstream/main（ahead=0）识别为已推送
    const customTrackedRefs = makeRefTreeSnapshot({
      repoId: 'repo-custom-ref',
      stateVersion: 20,
      headOid: HEAD_OID_NORMAL,
      localBranches: [
        {
          fullName: 'refs/heads/main',
          shortName: 'main',
          kind: 'LocalBranch',
          targetOid: HEAD_OID_NORMAL,
          isHead: true,
          upstreamFullName: 'refs/custom-remotes/upstream/main',
          aheadBehind: { ahead: 0, behind: 0, diverged: false },
          remoteName: null,
        },
      ],
      remoteBranches: [],
    });

    const evalCustom = evaluateAmendPushedRiskFromRefs(customTrackedRefs, HEAD_OID_NORMAL);
    expect(evalCustom).toEqual({
      determined: true,
      isPushedToUpstream: true,
      upstreamRef: 'refs/custom-remotes/upstream/main',
      usedCustomTrackingRef: true,
    });

    // 2. 纯评估器：本地跟踪分支（remote="." -> refs/heads/develop）不误报为已推送到远端
    const localTrackingRefs = makeRefTreeSnapshot({
      repoId: 'repo-custom-ref',
      stateVersion: 21,
      headOid: HEAD_OID_NORMAL,
      localBranches: [
        {
          fullName: 'refs/heads/main',
          shortName: 'main',
          kind: 'LocalBranch',
          targetOid: HEAD_OID_NORMAL,
          isHead: true,
          upstreamFullName: 'refs/heads/develop',
          aheadBehind: { ahead: 0, behind: 0, diverged: false },
          remoteName: null,
        },
      ],
      remoteBranches: [],
    });
    expect(evaluateAmendPushedRiskFromRefs(localTrackingRefs, HEAD_OID_NORMAL)).toEqual({
      determined: true,
      isPushedToUpstream: false,
      upstreamRef: null,
      usedCustomTrackingRef: false,
    });

    // 3. Store 端到端：即使后端（reader.rs 仅识别 refs/remotes/）返回 isPushedToUpstream=false，前端仍保留自定义跟踪引用告警
    const backendUnawareLoader: AmendBaselineLoader = async ({ repoId }) =>
      makeAmendBaseline({
        repoId,
        headOid: HEAD_OID_NORMAL,
        isPushedToUpstream: false,
        upstreamRef: null,
      });

    const store = createDraftStore({
      repoId: 'repo-custom-ref',
      indexVersion: 1,
      headOid: HEAD_OID_NORMAL,
    });
    await store.setAmend(true, { baselineLoader: backendUnawareLoader });
    expect(store.amendBaseline?.isPushedToUpstream).toBe(false);

    const customSyncRes = await store.syncRepoRefs(customTrackedRefs, {
      baselineLoader: backendUnawareLoader,
    });
    expect(customSyncRes?.ok).toBe(true);
    expect(store.amendBaseline?.isPushedToUpstream).toBe(true);
    expect(store.amendBaseline?.upstreamRef).toBe('refs/custom-remotes/upstream/main');
    expect(store.amendBaseline?.warningMessage).toContain('refs/custom-remotes/upstream/main');

    // 即使随后触发显式后端重验，自定义跟踪引用的已推送判定仍被完整保留
    const explicitReverifyRes = await store.reverifyAmendPushedRisk({
      baselineLoader: backendUnawareLoader,
    });
    expect(explicitReverifyRes?.ok).toBe(true);
    expect(store.amendBaseline?.isPushedToUpstream).toBe(true);
    expect(store.amendBaseline?.upstreamRef).toBe('refs/custom-remotes/upstream/main');

    // 当自定义跟踪引用不再包含 HEAD（ahead=1）时正确撤销已推送告警
    const customAheadRefs = makeRefTreeSnapshot({
      repoId: 'repo-custom-ref',
      stateVersion: 22,
      headOid: HEAD_OID_NORMAL,
      localBranches: [
        {
          fullName: 'refs/heads/main',
          shortName: 'main',
          kind: 'LocalBranch',
          targetOid: HEAD_OID_NORMAL,
          isHead: true,
          upstreamFullName: 'refs/custom-remotes/upstream/main',
          aheadBehind: { ahead: 1, behind: 0, diverged: false },
          remoteName: null,
        },
      ],
      remoteBranches: [],
    });
    const customAheadRes = await store.syncRepoRefs(customAheadRefs, {
      baselineLoader: backendUnawareLoader,
    });
    expect(customAheadRes?.ok).toBe(true);
    expect(store.amendBaseline?.isPushedToUpstream).toBe(false);
    expect(store.amendBaseline?.warningMessage).toBeNull();
  });
});
