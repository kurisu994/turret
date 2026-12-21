import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { render } from 'svelte/server';
import { describe, expect, it, vi } from 'vitest';
import {
  emitLocalIpcEvent,
  type AllowedActions,
  type CommandError,
  type CommitRequest,
  type IpcStreamFrame,
  type RepoSnapshot,
} from '$lib/ipc';
import {
  BODY_LINE_SOFT_LIMIT,
  NO_VERIFY_SCOPE_NOTE,
  REPO_COMMIT_HOOK_OUTPUT_EVENT,
  SUBJECT_SOFT_LIMIT,
  computeBodyMaxLineLength,
  countCodePoints,
  createDraftStore,
  extractErrorStderr,
  isIpcStreamFrame,
  parseCommitMessage,
  parseCommitMessagePreview,
  parseFenceLine,
  stripOuterMarkdownFence,
  type AiStreamCancelReason,
  type AiStreamIdentity,
  type CommitHookOutputEvent,
} from '$stores/draft.svelte';
import Composer from '../../src/components/working-copy/Composer.svelte';

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const REPO_ROOT = path.resolve(__dirname, '../..');

interface ReplayContractCaseExpected {
  terminalKind: 'completed' | 'failed' | 'cancelled';
  subject?: string;
  body?: string;
  lastSeq?: number;
  preservesUserDraft: boolean;
  canAdoptPreview?: boolean;
  errorCode?: CommandError['code'];
}

interface ReplayContractCase {
  id: string;
  description?: string;
  identity: AiStreamIdentity;
  stateVersion: number;
  initialDraft: {
    subject: string;
    body: string;
  };
  forbiddenSubstrings?: string[];
  frames: unknown[];
  expected: ReplayContractCaseExpected;
}

interface ReplayContractDocument {
  schemaVersion: number;
  producer?: string;
  cases: ReplayContractCase[];
}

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
    repoId: 'repo-10d2',
    worktreePath: '/tmp/turret-10d2',
    gitDirPath: '/tmp/turret-10d2/.git',
    stateVersion: 5,
    indexVersion: 3,
    headKind: 'Normal',
    headBranch: 'main',
    headOid: 'a1b2c3d4e5f60718293a4b5c6d7e8f9012345678',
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

describe('10D.2 50/72 字符软提示与绝不截断（a09）', () => {
  it('按 Unicode 字符数准确统计 50/72 边界并在超限时仅软提示、100% 完整保留原文', async () => {
    expect(SUBJECT_SOFT_LIMIT).toBe(50);
    expect(BODY_LINE_SOFT_LIMIT).toBe(72);

    const store = createDraftStore('repo-10d2');

    // 精确边界：50 字符不告警，51 字符触发软告警且绝不截断
    const subjectAt50 = 'a'.repeat(49) + '🚀';
    expect(countCodePoints(subjectAt50)).toBe(50);
    store.setSubject(subjectAt50);
    expect(store.subject).toBe(subjectAt50);
    expect(store.subjectLength).toBe(50);
    expect(store.subjectOverLimit).toBe(false);

    const longSubject =
      'feat(working-copy): 完整保留超过五十个字符的提交标题与表情🚀绝不允许任何静默截断行为发生';
    expect(countCodePoints(longSubject)).toBeGreaterThan(50);
    store.setSubject(longSubject);
    expect(store.subject).toBe(longSubject);
    expect(store.subjectLength).toBe(countCodePoints(longSubject));
    expect(store.subjectOverLimit).toBe(true);

    // Body 精确边界：72 字符行不告警，73+ 字符行告警且完整保留所有行
    const bodyAt72 = `${'x'.repeat(72)}\n短行`;
    expect(computeBodyMaxLineLength(bodyAt72)).toBe(72);
    store.setBody(bodyAt72);
    expect(store.body).toBe(bodyAt72);
    expect(store.bodyMaxLineLength).toBe(72);
    expect(store.bodyOverLimit).toBe(false);

    const longBodyLine =
      '这是一段故意超过七十二个字符限制的详细正文行，用于验证提交面板仅做警示色提示而绝不截断用户输入内容_1234567890abcdef_extra_chars_to_exceed_72';
    const fullBody = `第一段简短说明\n\n${longBodyLine}\n第三行收尾`;
    expect(countCodePoints(longBodyLine)).toBeGreaterThan(72);
    store.setBody(fullBody);
    expect(store.body).toBe(fullBody);
    expect(store.bodyMaxLineLength).toBe(countCodePoints(longBodyLine));
    expect(store.bodyOverLimit).toBe(true);

    // 提交请求透传的 subject 与 body 必须 100% 保持原样不截断
    const capturedRequests: CommitRequest[] = [];
    const committedSnap = makeSnapshot({
      stateVersion: 6,
      indexVersion: 4,
      headOid: 'bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb',
    });
    const res = await store.commit(
      {
        repoId: 'repo-10d2',
        stateVersion: 5,
        indexVersion: 3,
        operationId: 'op-long-commit',
      },
      async (req) => {
        capturedRequests.push(req);
        return committedSnap;
      },
    );

    expect(res.ok).toBe(true);
    expect(res.stale).toBe(false);
    expect(capturedRequests).toHaveLength(1);
    expect(capturedRequests[0]?.subject).toBe(longSubject);
    expect(capturedRequests[0]?.body).toBe(fullBody);
  });

  it('Composer SSR 渲染 50/72 警示标记且源码严禁 maxlength 截断或硬编码 px/em', () => {
    const store = createDraftStore('repo-10d2');
    const longSubject = 'feat(composer): '.padEnd(64, '测');
    const longBody = '正文行'.repeat(30);
    store.setSubject(longSubject);
    store.setBody(longBody);

    const { body } = render(Composer, {
      props: {
        store,
        snapshot: makeSnapshot(),
      },
    });

    expect(body).toContain('data-focus-scope="composer"');
    expect(body).toContain('data-testid="composer-root"');
    expect(body).toContain('data-testid="composer-subject-counter"');
    expect(body).toContain('data-testid="composer-body-counter"');
    expect(body).toMatch(/data-testid="composer-subject-counter"[^>]*data-over-limit="true"/);
    expect(body).toMatch(/data-testid="composer-body-counter"[^>]*data-over-limit="true"/);
    expect(body).toContain(longSubject);
    expect(body).toContain(longBody);
    expect(body).not.toMatch(/\bmaxlength\s*=/i);

    const composerSource = fs.readFileSync(
      path.join(REPO_ROOT, 'src/components/working-copy/Composer.svelte'),
      'utf8',
    );
    expect(composerSource).not.toMatch(/\bmaxlength\s*=/i);
    const styleMatch = /<style[^>]*>([\s\S]*?)<\/style>/i.exec(composerSource);
    expect(styleMatch).not.toBeNull();
    const styleBody = (styleMatch?.[1] ?? '').replace(/\/\*[\s\S]*?\*\//g, '');
    expect(styleBody).not.toMatch(/\b\d+(?:\.\d+)?(?:px|em)\b/);
  });
});

describe('10D.2 普通提交、忙碌态禁用、Hook 实时输出、保稿与 --no-verify 透传（a09 / P1-13）', () => {
  it('空 Subject 禁止提交并禁用按钮；普通提交成功透传全部 CommitRequest 字段、接收实时 Hook 事件并清空草稿', async () => {
    const store = createDraftStore('repo-10d2');
    const executor = vi.fn(async (_req: CommitRequest) => makeSnapshot({ stateVersion: 6 }));

    // 空标题拒绝提交且不调用执行器
    const emptyResult = await store.commit(
      { repoId: 'repo-10d2', stateVersion: 5, indexVersion: 3 },
      executor,
    );
    expect(emptyResult.ok).toBe(false);
    expect(emptyResult.stale).toBe(false);
    expect(emptyResult.error?.code).toBe('InvalidInput');
    expect(executor).not.toHaveBeenCalled();

    const disabledRender = render(Composer, {
      props: { store, snapshot: makeSnapshot() },
    });
    expect(disabledRender.body).toMatch(/data-testid="composer-commit-button"[^>]*disabled/);
    expect(disabledRender.body).toMatch(
      /data-testid="composer-commit-button"[^>]*aria-disabled="true"/,
    );

    // 填写草稿并发起提交，校验提交中忙碌态、实时 Hook 事件订阅与并发重入防护
    store.setSubject('feat: wire repo_commit');
    store.setBody('Ensure draft resets only on real commit success.');
    const revBeforeCommit = store.draftRevision;

    let resolveCommit!: (snap: RepoSnapshot) => void;
    const receivedRequests: CommitRequest[] = [];
    const pendingCommit = store.commit(
      {
        repoId: 'repo-10d2',
        stateVersion: 5,
        indexVersion: 3,
        operationId: 'op-commit-normal-1',
      },
      (req) => {
        receivedRequests.push(req);
        return new Promise<RepoSnapshot>((resolve) => {
          resolveCommit = resolve;
        });
      },
    );

    expect(store.submitting).toBe(true);

    // 在途期间实时收到后端 Hook 事件：匹配的事件立即落盘，异仓/异 opId/乱序事件全部过滤
    const emitHook = (payload: CommitHookOutputEvent) =>
      emitLocalIpcEvent<CommitHookOutputEvent>({
        eventName: REPO_COMMIT_HOOK_OUTPUT_EVENT,
        repoId: payload.repoId,
        stateVersion: null,
        seq: payload.seq,
        payload,
      });

    emitHook({
      repoId: 'repo-other',
      operationId: 'op-commit-normal-1',
      seq: 1,
      line: 'FOREIGN_REPO_IGNORED',
    });
    emitHook({
      repoId: 'repo-10d2',
      operationId: 'op-other',
      seq: 1,
      line: 'FOREIGN_OP_IGNORED',
    });
    emitHook({
      repoId: 'repo-10d2',
      operationId: 'op-commit-normal-1',
      seq: 1,
      line: '[pre-commit] live step 1',
    });
    emitHook({
      repoId: 'repo-10d2',
      operationId: 'op-commit-normal-1',
      seq: 1,
      line: 'DUPLICATE_SEQ_IGNORED',
    });
    emitHook({
      repoId: 'repo-10d2',
      operationId: 'op-commit-normal-1',
      seq: 2,
      line: '[pre-commit] live step 2 ok',
    });

    expect(store.hookLogs).toEqual([
      '[pre-commit] live step 1',
      '[pre-commit] live step 2 ok',
    ]);

    // 提交进行中渲染忙碌态、实时 Hook 日志并禁用提交按钮
    const busyRender = render(Composer, {
      props: { store, snapshot: makeSnapshot() },
    });
    expect(busyRender.body).toContain('提交中...');
    expect(busyRender.body).toContain('data-testid="composer-hook-activity"');
    expect(busyRender.body).toContain('[pre-commit] live step 1');
    expect(busyRender.body).toMatch(/data-testid="composer-commit-button"[^>]*aria-busy="true"/);

    // 并发重入被拦截且不覆盖草稿
    const reentrant = await store.commit(
      { repoId: 'repo-10d2', stateVersion: 5, indexVersion: 3 },
      executor,
    );
    expect(reentrant.ok).toBe(false);
    expect(reentrant.stale).toBe(false);
    expect(executor).not.toHaveBeenCalled();

    const nextSnap = makeSnapshot({
      stateVersion: 6,
      indexVersion: 4,
      headOid: 'cccccccccccccccccccccccccccccccccccccccc',
    });
    resolveCommit(nextSnap);

    const okResult = await pendingCommit;
    expect(okResult.ok).toBe(true);
    expect(okResult.stale).toBe(false);
    expect(okResult.snapshot).toEqual(nextSnap);
    expect(receivedRequests).toHaveLength(1);
    expect(receivedRequests[0]).toEqual({
      repoId: 'repo-10d2',
      subject: 'feat: wire repo_commit',
      body: 'Ensure draft resets only on real commit success.',
      amend: false,
      noVerify: false,
      operationId: 'op-commit-normal-1',
      expectedStateVersion: 5,
      expectedIndexVersion: 3,
    });

    // 仅提交成功后清空草稿并递增 draftRevision，同时保留成功退出时的 Hook 诊断输出
    expect(store.submitting).toBe(false);
    expect(store.subject).toBe('');
    expect(store.body).toBe('');
    expect(store.lastError).toBeNull();
    expect(store.lastErrorStderr).toBeNull();
    expect(store.hookLogs).toEqual([
      '[pre-commit] live step 1',
      '[pre-commit] live step 2 ok',
    ]);
    expect(store.draftRevision).toBe(revBeforeCommit + 1);

    // 提交结束后迟到 Hook 事件不得再写入（监听已在 finally 中释放）
    emitHook({
      repoId: 'repo-10d2',
      operationId: 'op-commit-normal-1',
      seq: 3,
      line: 'LATE_AFTER_FINISH_IGNORED',
    });
    expect(store.hookLogs).toHaveLength(2);
  });

  it('pre-commit / commit-msg Hook 拒绝与 ExternalLock/RepoConflict/StaleState 均 100% 保留草稿并展示 stderr 面板', async () => {
    const store = createDraftStore('repo-10d2');
    const draftSubject = 'fix(hooks): preserve user draft on hook rejection';
    const draftBody = 'Line 1: keep intact\nLine 2: ready for immediate retry';
    store.setSubject(draftSubject);
    store.setBody(draftBody);

    // 1. pre-commit HookFailed（带多行 stderr，版本未前进）
    const preCommitError: CommandError = {
      code: 'HookFailed',
      message: 'Git pre-commit hook failed: lint check failed',
      retryable: false,
      details: {
        exitCode: 1,
        stderr: 'pre-commit: eslint found 2 errors\nsrc/app.ts:14 unused variable',
      },
      operationId: 'op-hook-pre',
      latestStateVersion: 5,
      latestIndexVersion: 3,
    };

    const preResult = await store.commit(
      { repoId: 'repo-10d2', stateVersion: 5, indexVersion: 3 },
      async () => {
        store.appendHookLog('[pre-commit] running lint...');
        throw preCommitError;
      },
    );

    expect(preResult.ok).toBe(false);
    expect(preResult.stale).toBe(false);
    expect(preResult.error?.code).toBe('HookFailed');
    expect(store.submitting).toBe(false);
    // 绝不清空草稿
    expect(store.subject).toBe(draftSubject);
    expect(store.body).toBe(draftBody);
    expect(store.lastError?.code).toBe('HookFailed');
    expect(store.lastCommitError?.code).toBe('HookFailed');
    expect(store.lastErrorStderr).toBe(
      'pre-commit: eslint found 2 errors\nsrc/app.ts:14 unused variable',
    );
    expect(extractErrorStderr(preCommitError)).toBe(store.lastErrorStderr);
    expect(store.hookLogs).toEqual([
      '[pre-commit] running lint...',
      'pre-commit: eslint found 2 errors',
      'src/app.ts:14 unused variable',
    ]);

    // SSR 验证错误面板、保稿提示与 stderr 详细输出均可见
    const expandedRender = render(Composer, {
      props: { store, snapshot: makeSnapshot() },
    });
    expect(expandedRender.body).toContain('data-testid="composer-error-panel"');
    expect(expandedRender.body).toContain('data-error-code="HookFailed"');
    expect(expandedRender.body).toContain('data-testid="composer-draft-preserved-notice"');
    expect(expandedRender.body).toContain('data-testid="composer-hook-details-toggle"');
    expect(expandedRender.body).toContain('aria-expanded="true"');
    expect(expandedRender.body).toContain('data-testid="composer-error-stderr"');
    expect(expandedRender.body).toContain('pre-commit: eslint found 2 errors');
    expect(expandedRender.body).toContain('data-testid="composer-hook-logs"');
    expect(expandedRender.body).toContain(draftSubject);
    expect(expandedRender.body).toContain(draftBody);

    // 验证收起态隐藏详细输出块
    const collapsedRender = render(Composer, {
      props: { store, snapshot: makeSnapshot(), defaultDetailsExpanded: false },
    });
    expect(collapsedRender.body).toContain('aria-expanded="false"');
    expect(collapsedRender.body).not.toContain('data-testid="composer-hook-details"');

    // 2. commit-msg HookFailed、ExternalLock、RepoConflict、StaleState 均不得清空草稿
    const failureCases: CommandError[] = [
      {
        code: 'HookFailed',
        message: 'Git commit-msg hook failed: missing ticket prefix',
        retryable: false,
        details: { exitCode: 1, stderr: 'commit-msg: subject must include JIRA-123' },
      },
      {
        code: 'ExternalLock',
        message: 'Another git process holds .git/index.lock',
        retryable: true,
        details: { lockPath: '.git/index.lock' },
      },
      {
        code: 'RepoConflict',
        message: 'Unresolved merge conflicts exist',
        retryable: false,
        details: null,
      },
      {
        code: 'StaleState',
        message: 'Index changed externally before commit',
        retryable: true,
        details: null,
        latestStateVersion: 6,
        latestIndexVersion: 4,
      },
    ];

    for (const errCase of failureCases) {
      const failRes = await store.commit(
        { repoId: 'repo-10d2', stateVersion: 5, indexVersion: 3 },
        async () => {
          throw errCase;
        },
      );
      expect(failRes.ok).toBe(false);
      expect(failRes.stale).toBe(false);
      expect(failRes.error?.code).toBe(errCase.code);
      expect(store.subject).toBe(draftSubject);
      expect(store.body).toBe(draftBody);
    }
  });

  it('--no-verify 标志正确透传，且界面明确如实标注仅跳过客户端可跳过钩子', async () => {
    const store = createDraftStore('repo-10d2');
    store.setSubject('chore: bypass pre-commit after review');
    store.setNoVerify(true);

    const rendered = render(Composer, {
      props: { store, snapshot: makeSnapshot() },
    });
    expect(rendered.body).toContain('data-testid="composer-no-verify-checkbox"');
    expect(rendered.body).toMatch(/data-testid="composer-no-verify-checkbox"[^>]*checked/);
    expect(rendered.body).toContain('data-testid="composer-no-verify-note"');
    expect(rendered.body).toContain(NO_VERIFY_SCOPE_NOTE);
    expect(NO_VERIFY_SCOPE_NOTE).toContain('pre-commit');
    expect(NO_VERIFY_SCOPE_NOTE).toContain('commit-msg');
    expect(NO_VERIFY_SCOPE_NOTE).toContain('服务端钩子');

    const sentRequests: CommitRequest[] = [];
    const res = await store.commit(
      { repoId: 'repo-10d2', stateVersion: 5, indexVersion: 3, operationId: 'op-noverify' },
      async (req) => {
        sentRequests.push(req);
        return makeSnapshot({ stateVersion: 6, indexVersion: 4 });
      },
    );

    expect(res.ok).toBe(true);
    expect(sentRequests).toHaveLength(1);
    expect(sentRequests[0]?.noVerify).toBe(true);
    // 提交成功后自动复位 noVerify 避免误伤下一次正常提交
    expect(store.noVerify).toBe(false);
  });
});

describe('10D.2 P1-11 跨仓库草稿/选项严格隔离与首次挂载绑定防护', () => {
  it('A->B->A 切仓完整保留各仓独立草稿、提交选项、draftRevision、Hook 日志与错误且绝不串仓', async () => {
    const store = createDraftStore('repo-a');
    store.setSubject('feat(a): draft in repo A');
    store.setBody('Detailed body for repo A');
    store.setNoVerify(true);
    store.setAmend(true);
    store.appendHookLog('[repo-a] hook diagnostic');
    const revA = store.draftRevision;

    // 切到 repo-b：获得干净独立槽位，绝不继承 repo-a 的草稿或 noVerify/amend
    store.resetForRepoSwitch('repo-b', 1);
    expect(store.activeRepoId).toBe('repo-b');
    expect(store.subject).toBe('');
    expect(store.body).toBe('');
    expect(store.noVerify).toBe(false);
    expect(store.amend).toBe(false);
    expect(store.hookLogs).toEqual([]);
    expect(store.lastCommitError).toBeNull();

    // 在 repo-b 编写独立草稿
    store.setSubject('fix(b): independent draft in repo B');
    store.setBody('Body only for B');
    const revB = store.draftRevision;

    // 切回 repo-a：完整还原 repo-a 的原稿、选项、修订号与日志
    store.resetForRepoSwitch('repo-a', 3);
    expect(store.activeRepoId).toBe('repo-a');
    expect(store.subject).toBe('feat(a): draft in repo A');
    expect(store.body).toBe('Detailed body for repo A');
    expect(store.noVerify).toBe(true);
    expect(store.amend).toBe(true);
    expect(store.draftRevision).toBe(revA);
    expect(store.hookLogs).toEqual(['[repo-a] hook diagnostic']);

    // 再切回 repo-b：repo-b 原稿同样毫发无损
    store.resetForRepoSwitch('repo-b');
    expect(store.subject).toBe('fix(b): independent draft in repo B');
    expect(store.body).toBe('Body only for B');
    expect(store.noVerify).toBe(false);
    expect(store.amend).toBe(false);
    expect(store.draftRevision).toBe(revB);

    // 切到 null（关闭当前仓）后再次打开 repo-a，仍保留 A 仓草稿；调用 reset() 才全量清空
    store.resetForRepoSwitch(null);
    expect(store.activeRepoId).toBeNull();
    expect(store.subject).toBe('');
    store.resetForRepoSwitch('repo-a');
    expect(store.subject).toBe('feat(a): draft in repo A');
  });

  it('commit() 入口强制校验 params.repoId === activeRepoId，错仓与未绑定仓库一律拒绝且不调用 executor', async () => {
    const executor = vi.fn(async (_req: CommitRequest) =>
      makeSnapshot({ repoId: 'repo-b', stateVersion: 2 }),
    );

    // 1. A 仓草稿 + noVerify=true，强行传 repo-b 必须直接拒绝
    const storeA = createDraftStore('repo-a');
    storeA.setSubject('A secret commit message');
    storeA.setBody('Must never be committed into repo B');
    storeA.setNoVerify(true);

    const mismatchRes = await storeA.commit(
      { repoId: 'repo-b', stateVersion: 1, indexVersion: 1 },
      executor,
    );
    expect(mismatchRes.ok).toBe(false);
    expect(mismatchRes.stale).toBe(false);
    expect(mismatchRes.error?.code).toBe('InvalidInput');
    expect(mismatchRes.request).toBeNull();
    expect(executor).not.toHaveBeenCalled();
    // A 仓原稿与选项完整保留且不受污染
    expect(storeA.subject).toBe('A secret commit message');
    expect(storeA.noVerify).toBe(true);

    // 2. 未绑定仓库（repoId === null）时直接拒绝提交
    const unboundStore = createDraftStore(null);
    unboundStore.setSubject('orphan draft');
    const unboundRes = await unboundStore.commit(
      { repoId: 'repo-a', stateVersion: 1, indexVersion: 1 },
      executor,
    );
    expect(unboundRes.ok).toBe(false);
    expect(unboundRes.stale).toBe(false);
    expect(unboundRes.error?.code).toBe('InvalidInput');
    expect(executor).not.toHaveBeenCalled();

    // 3. Composer 传入错仓 snapshot 时绝不回显 A 仓草稿/noVerify 且禁用 Commit 按钮；且组件源码首次挂载立即同步绑定
    const mismatchedRender = render(Composer, {
      props: {
        store: storeA,
        snapshot: makeSnapshot({ repoId: 'repo-b' }),
      },
    });
    expect(mismatchedRender.body).not.toContain('A secret commit message');
    expect(mismatchedRender.body).not.toMatch(/data-testid="composer-no-verify-checkbox"[^>]*checked/);
    expect(mismatchedRender.body).toMatch(/data-testid="composer-commit-button"[^>]*disabled/);

    const composerSource = fs.readFileSync(
      path.join(REPO_ROOT, 'src/components/working-copy/Composer.svelte'),
      'utf8',
    );
    expect(composerSource).toContain('if (currentStore.repoId !== nextRepoId)');
    expect(composerSource).not.toContain('lastSyncedRepoId !== undefined');
  });
});

describe('10D.2 P1-12 在途提交切仓/代际过期明确返回 stale=true 且不污染目标仓', () => {
  it('在途提交成功但期间发生切仓 A->B 时返回 { ok: false, stale: true, snapshot: null } 且不污染 B 仓', async () => {
    const store = createDraftStore('repo-a');
    store.setSubject('commit A in flight');
    store.setBody('body A');

    let resolveCommitA!: (snap: RepoSnapshot) => void;
    const inFlightA = store.commit(
      { repoId: 'repo-a', stateVersion: 5, indexVersion: 3, operationId: 'op-a-inflight' },
      () =>
        new Promise<RepoSnapshot>((resolve) => {
          resolveCommitA = resolve;
        }),
    );

    expect(store.submitting).toBe(true);

    // 提交未完成时切换到 repo-b 并编写 B 仓草稿
    store.resetForRepoSwitch('repo-b', 1);
    store.setSubject('draft in repo B');
    expect(store.submitting).toBe(false);

    // 随后 repo-a 的提交在后端完成并返回 A 仓快照
    resolveCommitA(makeSnapshot({ repoId: 'repo-a', stateVersion: 6, indexVersion: 4 }));
    const resultA = await inFlightA;

    // 绝不返回 ok: true，绝不携带旧仓快照
    expect(resultA.ok).toBe(false);
    expect(resultA.stale).toBe(true);
    expect(resultA.snapshot).toBeNull();
    expect(resultA.error).toBeNull();

    // B 仓状态毫发无损
    expect(store.repoId).toBe('repo-b');
    expect(store.subject).toBe('draft in repo B');
    expect(store.submitting).toBe(false);
    expect(store.lastError).toBeNull();
  });

  it('在途提交失败或在刷新快照等待期间切仓同样返回 stale=true 且绝不污染新仓错误/快照', async () => {
    const store = createDraftStore('repo-a');
    store.setSubject('commit A will fail');

    let rejectCommitA!: (err: CommandError) => void;
    const inFlightFail = store.commit(
      { repoId: 'repo-a', stateVersion: 5, indexVersion: 3 },
      () =>
        new Promise<RepoSnapshot>((_resolve, reject) => {
          rejectCommitA = reject;
        }),
    );

    store.resetForRepoSwitch('repo-b', 2);
    store.setSubject('repo B clean draft');

    rejectCommitA({
      code: 'HookFailed',
      message: 'repo-a hook failed',
      retryable: false,
      details: { stderr: 'a-hook stderr' },
      latestStateVersion: 6,
      latestIndexVersion: 4,
    });

    const failRes = await inFlightFail;
    expect(failRes.ok).toBe(false);
    expect(failRes.stale).toBe(true);
    expect(failRes.snapshot).toBeNull();
    expect(failRes.error).toBeNull();
    expect(store.repoId).toBe('repo-b');
    expect(store.subject).toBe('repo B clean draft');
    expect(store.lastError).toBeNull();
    expect(store.requiresRefreshReview).toBe(false);

    // 场景 2：HookFailed 触发 refreshSnapshot 异步等待期间发生切仓
    const store2 = createDraftStore('repo-a');
    store2.setSubject('commit A triggers refresh');
    let resolveRefresh!: (snap: RepoSnapshot) => void;
    const onRefreshed = vi.fn();

    const inFlightRefresh = store2.commit(
      { repoId: 'repo-a', stateVersion: 5, indexVersion: 3 },
      async () => {
        const err: CommandError = {
          code: 'HookFailed',
          message: 'hook modified index',
          retryable: false,
          details: null,
          latestStateVersion: 6,
          latestIndexVersion: 4,
        };
        throw err;
      },
      {
        refreshSnapshot: () =>
          new Promise<RepoSnapshot>((resolve) => {
            resolveRefresh = resolve;
          }),
        onSnapshotRefreshed: onRefreshed,
      },
    );

    // 等待微任务让 executor 拒绝并进入 refreshSnapshot
    await Promise.resolve();
    await Promise.resolve();

    store2.resetForRepoSwitch('repo-b', 1);
    resolveRefresh(makeSnapshot({ repoId: 'repo-a', stateVersion: 6, indexVersion: 4 }));

    const refreshStaleRes = await inFlightRefresh;
    expect(refreshStaleRes.ok).toBe(false);
    expect(refreshStaleRes.stale).toBe(true);
    expect(refreshStaleRes.snapshot).toBeNull();
    expect(onRefreshed).not.toHaveBeenCalled();
    expect(store2.repoId).toBe('repo-b');
    expect(store2.requiresRefreshReview).toBe(false);
  });
});

describe('10D.2 P1-14 Hook 拒绝 / StaleState 自动刷新真实快照并阻止旧版本盲目重试', () => {
  it('HookFailed 推进版本后自动刷新并应用最新快照、完整保留草稿、确认前阻止重试、确认后阻止旧版本并放行新版本', async () => {
    const store = createDraftStore('repo-10d2');
    const originalSubject = 'feat(hooks): auto-refresh after pre-commit rewrite';
    const originalBody = 'Preserve every character while reviewing hook-mutated index.';
    store.setSubject(originalSubject);
    store.setBody(originalBody);

    const latestSnap = makeSnapshot({
      repoId: 'repo-10d2',
      stateVersion: 6,
      indexVersion: 4,
    });
    const refresher = vi.fn(async (id: string) => {
      expect(id).toBe('repo-10d2');
      return latestSnap;
    });
    const appliedSnapshots: RepoSnapshot[] = [];

    const hookMutatedErr: CommandError = {
      code: 'HookFailed',
      message: 'pre-commit modified index and exited 1',
      retryable: false,
      details: { stderr: 'prettier reformatted src/a.ts and staged it' },
      latestStateVersion: 6,
      latestIndexVersion: 4,
    };

    const failRes = await store.commit(
      { repoId: 'repo-10d2', stateVersion: 5, indexVersion: 3 },
      async () => {
        throw hookMutatedErr;
      },
      {
        refreshSnapshot: refresher,
        onSnapshotRefreshed: (snap) => {
          appliedSnapshots.push(snap);
        },
      },
    );

    expect(failRes.ok).toBe(false);
    expect(failRes.stale).toBe(false);
    expect(failRes.error?.code).toBe('HookFailed');
    expect(failRes.refreshedSnapshot).toEqual(latestSnap);
    expect(refresher).toHaveBeenCalledTimes(1);
    expect(appliedSnapshots).toEqual([latestSnap]);
    expect(store.subject).toBe(originalSubject);
    expect(store.body).toBe(originalBody);
    expect(store.requiresRefreshReview).toBe(true);
    expect(store.snapshotAppliedForReview).toBe(true);
    expect(store.pendingLatestVersions).toEqual({ stateVersion: 6, indexVersion: 4 });
    expect(store.refreshedSnapshot).toEqual(latestSnap);

    // Composer 渲染确认横幅并禁用 Commit 按钮
    const reviewRender = render(Composer, {
      props: { store, snapshot: latestSnap },
    });
    expect(reviewRender.body).toContain('data-testid="composer-refresh-review-banner"');
    expect(reviewRender.body).toContain('data-snapshot-applied="true"');
    expect(reviewRender.body).toContain('data-testid="composer-confirm-refresh-button"');
    expect(reviewRender.body).toMatch(/data-testid="composer-commit-button"[^>]*disabled/);

    // 确认前：拿旧版本 (5,3) 与新版本 (6,4) 盲目重试均被阻止且绝不调用 executor
    const retryExecutor = vi.fn(async (req: CommitRequest) =>
      makeSnapshot({
        repoId: req.repoId,
        stateVersion: req.expectedStateVersion + 1,
        indexVersion: req.expectedIndexVersion + 1,
      }),
    );

    const blockedOld = await store.commit(
      { repoId: 'repo-10d2', stateVersion: 5, indexVersion: 3 },
      retryExecutor,
    );
    expect(blockedOld.ok).toBe(false);
    expect(blockedOld.error?.code).toBe('StaleState');
    expect(retryExecutor).not.toHaveBeenCalled();

    const blockedBeforeConfirm = await store.commit(
      { repoId: 'repo-10d2', stateVersion: 6, indexVersion: 4 },
      retryExecutor,
    );
    expect(blockedBeforeConfirm.ok).toBe(false);
    expect(blockedBeforeConfirm.error?.code).toBe('StaleState');
    expect(retryExecutor).not.toHaveBeenCalled();

    // 用户确认最新暂存内容后：旧版本 (5,3) 仍被拦截，最新快照版本 (6,4) 顺利提交成功
    expect(store.acknowledgeSnapshotRefresh()).toBe(true);
    expect(store.requiresRefreshReview).toBe(false);

    const stillBlockedOld = await store.commit(
      { repoId: 'repo-10d2', stateVersion: 5, indexVersion: 3 },
      retryExecutor,
    );
    expect(stillBlockedOld.ok).toBe(false);
    expect(stillBlockedOld.error?.code).toBe('StaleState');
    expect(retryExecutor).not.toHaveBeenCalled();

    const okRetry = await store.commit(
      { repoId: 'repo-10d2', stateVersion: 6, indexVersion: 4 },
      retryExecutor,
    );
    expect(okRetry.ok).toBe(true);
    expect(retryExecutor).toHaveBeenCalledTimes(1);
    expect(retryExecutor.mock.calls[0]?.[0]?.expectedStateVersion).toBe(6);
    expect(retryExecutor.mock.calls[0]?.[0]?.expectedIndexVersion).toBe(4);
    expect(retryExecutor.mock.calls[0]?.[0]?.subject).toBe(originalSubject);
    expect(retryExecutor.mock.calls[0]?.[0]?.body).toBe(originalBody);
  });

  it('StaleState 后若自动刷新失败，在成功拉取并应用最新快照前不允许跳过确认', async () => {
    const store = createDraftStore('repo-10d2');
    store.setSubject('keep draft during refresh retry');

    const failRes = await store.commit(
      { repoId: 'repo-10d2', stateVersion: 5, indexVersion: 3 },
      async () => {
        const err: CommandError = {
          code: 'StaleState',
          message: 'HEAD advanced externally',
          retryable: true,
          details: null,
          latestStateVersion: 8,
          latestIndexVersion: 5,
        };
        throw err;
      },
      {
        refreshSnapshot: async () => {
          throw new Error('temporary io error');
        },
      },
    );

    expect(failRes.ok).toBe(false);
    expect(store.requiresRefreshReview).toBe(true);
    expect(store.snapshotAppliedForReview).toBe(false);
    expect(store.subject).toBe('keep draft during refresh retry');

    // 尚未应用最新快照时，确认操作必须返回 false，且无法跳过阻止
    expect(store.acknowledgeSnapshotRefresh()).toBe(false);
    expect(store.requiresRefreshReview).toBe(true);

    // 收到不够新的旧快照 (7, 4) 仍不可确认
    expect(
      store.applyRefreshedSnapshot(
        makeSnapshot({ repoId: 'repo-10d2', stateVersion: 7, indexVersion: 4 }),
      ),
    ).toBe(true);
    expect(store.snapshotAppliedForReview).toBe(false);
    expect(store.acknowledgeSnapshotRefresh()).toBe(false);

    // 手动重新刷新拿到满足 (8, 5) 的最新快照后，确认按钮解锁并允许提交
    const latest = makeSnapshot({ repoId: 'repo-10d2', stateVersion: 8, indexVersion: 5 });
    const manuallyRefreshed = await store.refreshLatestSnapshot(async () => latest);
    expect(manuallyRefreshed).toEqual(latest);
    expect(store.snapshotAppliedForReview).toBe(true);
    expect(store.acknowledgeSnapshotRefresh()).toBe(true);
    expect(store.requiresRefreshReview).toBe(false);
  });
});

describe('10D.2 P1-21 + P2-04 与 Rust ai-client 100% 逐字符一致的 Fence 嵌套与空行解析', () => {
  it('parseFenceLine、stripOuterMarkdownFence 与 parseCommitMessagePreview 精确支持同宽嵌套子代码块与各类围栏边界', () => {
    expect(parseFenceLine('```gitcommit')).toEqual({
      char: '`',
      length: 3,
      info: 'gitcommit',
    });
    expect(parseFenceLine('~~~~  markdown  ')).toEqual({
      char: '~',
      length: 4,
      info: 'markdown',
    });
    expect(parseFenceLine('```')).toEqual({ char: '`', length: 3, info: '' });
    // 反引号围栏的 info 中包含反引号必须拒绝（防行内代码误判）
    expect(parseFenceLine('```inline`code')).toBeNull();
    expect(parseFenceLine('``too-short')).toBeNull();

    // P1-21 精确反例：外层 3 反引号 ```gitcommit 包裹同宽 3 反引号 ```rust 子代码块
    const nestedSameWidth = [
      '```gitcommit',
      'feat(ai): 修复跨字节 UTF-8 解码与提交消息解析 🚀✨🎉',
      '',
      '第一段说明：完整保留中文字符与表情符号，杜绝替换乱码。',
      '',
      '第二段包含内部代码块示例：',
      '```rust',
      'fn preserve_inner_code_block() {',
      '    println!("保留内部围栏");',
      '}',
      '```',
      '',
      '第三段总结：多段正文与换行结构完全一致。',
      '```',
    ].join('\n');

    const parsedSameWidth = parseCommitMessagePreview(nestedSameWidth);
    expect(parsedSameWidth).toEqual(parseCommitMessage(nestedSameWidth));
    expect(parsedSameWidth.subject).toBe(
      'feat(ai): 修复跨字节 UTF-8 解码与提交消息解析 🚀✨🎉',
    );
    expect(parsedSameWidth.body).toBe(
      [
        '第一段说明：完整保留中文字符与表情符号，杜绝替换乱码。',
        '',
        '第二段包含内部代码块示例：',
        '```rust',
        'fn preserve_inner_code_block() {',
        '    println!("保留内部围栏");',
        '}',
        '```',
        '',
        '第三段总结：多段正文与换行结构完全一致。',
      ].join('\n'),
    );

    // 4 反引号外层包裹 3 反引号子代码块
    const nestedWider = '````markdown\nfix: preserve code block\n\n```ts\nconst ok = true;\n```\n````';
    expect(parseCommitMessagePreview(nestedWider)).toEqual({
      subject: 'fix: preserve code block',
      body: '```ts\nconst ok = true;\n```',
    });

    // 波浪线围栏支持
    const tildeFenced = '~~~gitcommit\nchore: tilde fence\n\nBody line\n~~~';
    expect(parseCommitMessagePreview(tildeFenced)).toEqual({
      subject: 'chore: tilde fence',
      body: 'Body line',
    });

    // 未闭合外层、独立两段代码块与内嵌未闭合子围栏均必须原样返回 raw（不误剥离）
    const unpaired = '```gitcommit\r\nfeat: still open';
    expect(stripOuterMarkdownFence(unpaired)).toBe(unpaired);

    const twoBlocks = '```ts\na()\n```\nmiddle\n```ts\nb()\n```';
    expect(stripOuterMarkdownFence(twoBlocks)).toBe(twoBlocks);

    const unclosedInner = '```gitcommit\nfeat: bad inner\n```rust\nfn x() {}\n```';
    expect(stripOuterMarkdownFence(unclosedInner)).toBe(unclosedInner);
  });

  it('P2-04 仅消费标题后唯一 1 行空白分隔符，完整保留正文首尾空行、空白行与全部内部换行', () => {
    // 标题后有多余空行、空白行，且正文尾部带空行
    const rawWithBlanks = 'feat: preserve body whitespace\n\n\n   \nFirst body line\n\nSecond body line\n\n';
    expect(parseCommitMessagePreview(rawWithBlanks)).toEqual({
      subject: 'feat: preserve body whitespace',
      body: '\n   \nFirst body line\n\nSecond body line\n\n',
    });

    // 标题后紧跟正文（无分隔空行）时不消费正文首行，且保留尾空行
    const noSeparator = 'fix: immediate body\nLine 1\nLine 2\n';
    expect(parseCommitMessagePreview(noSeparator)).toEqual({
      subject: 'fix: immediate body',
      body: 'Line 1\nLine 2\n',
    });

    // 标题后全为空白行时 body 为空字符串
    const trailingBlanksOnly = 'docs: subject only\n\n   \n\t\n';
    expect(parseCommitMessagePreview(trailingBlanksOnly)).toEqual({
      subject: 'docs: subject only',
      body: '',
    });

    // CRLF 与独立 CR 规范化后解析完全一致
    const crlfWrapped = '```gitcommit\r\nfeat: crlf\r\n\r\n\r\nbody line\r\n\r\n```';
    expect(parseCommitMessagePreview(crlfWrapped)).toEqual({
      subject: 'feat: crlf',
      body: '\nbody line\n',
    });

    // 纯空白输入返回空 subject 与空 body
    expect(parseCommitMessagePreview('  \n\t\r\n  ')).toEqual({
      subject: '',
      body: '',
    });
  });
});

describe('10D.2 草稿与 AI 流式预览分离、手动编辑优先、P2-03 失效禁采纳与 P2-11 本地代际防护（a12）', () => {
  it('流式生成期间严格隔离用户草稿；手动编辑立即中断流并屏蔽迟到旧帧，有效完成预览可采纳', () => {
    const store = createDraftStore('repo-10d2');
    store.setSubject('user original subject');
    store.setBody('user original body');

    const cancelledEvents: Array<{ identity: AiStreamIdentity; reason: AiStreamCancelReason }> = [];
    const identity: AiStreamIdentity = {
      requestId: 'ai-req-100',
      operationId: 'op-ai-100',
      repoId: 'repo-10d2',
      indexVersion: 3,
      draftRevision: store.draftRevision,
    };

    expect(
      store.beginAiStream(identity, (id, reason) => {
        cancelledEvents.push({ identity: id, reason });
      }),
    ).toBe(true);

    expect(store.streamPhase).toBe('streaming');
    // 开启流式预览绝不清空用户原有草稿
    expect(store.subject).toBe('user original subject');
    expect(store.body).toBe('user original body');

    expect(
      store.applyStreamFrame({
        kind: 'delta',
        requestId: 'ai-req-100',
        operationId: 'op-ai-100',
        seq: 1,
        chunk: 'feat(draft): streamed subject\n\n',
      }),
    ).toBe(true);
    expect(
      store.applyStreamFrame({
        kind: 'delta',
        requestId: 'ai-req-100',
        operationId: 'op-ai-100',
        seq: 2,
        chunk: 'Streamed body details.',
      }),
    ).toBe(true);

    // 预览更新但用户草稿纹丝不动
    expect(store.previewSubject).toBe('feat(draft): streamed subject');
    expect(store.previewBody).toBe('Streamed body details.');
    expect(store.subject).toBe('user original subject');
    expect(store.body).toBe('user original body');

    // SSR 验证草稿区与 AI 预览区视觉分离且展示采纳/放弃/停止按钮
    const streamingRender = render(Composer, {
      props: { store, snapshot: makeSnapshot() },
    });
    expect(streamingRender.body).toContain('data-testid="composer-draft-section"');
    expect(streamingRender.body).toContain('data-testid="composer-ai-preview"');
    expect(streamingRender.body).toContain('data-testid="composer-ai-stop-button"');
    expect(streamingRender.body).toContain('data-testid="composer-ai-adopt-button"');
    expect(streamingRender.body).toContain('data-testid="composer-ai-dismiss-button"');
    expect(streamingRender.body).toContain('user original subject');
    expect(streamingRender.body).toContain('feat(draft): streamed subject');

    // 用户手动编辑：立即中止流式预览、触发取消回调并禁止采纳已取消预览
    store.setSubject('manual override subject');
    expect(store.streamPhase).toBe('cancelled');
    expect(store.terminalSeen).toBe(true);
    expect(store.cancelledByManualEdit).toBe(true);
    expect(store.canAdoptPreview).toBe(false);
    expect(store.adoptAiPreview()).toBe(false);
    expect(store.acceptPreview()).toBe(false);
    expect(store.subject).toBe('manual override subject');
    expect(cancelledEvents).toHaveLength(1);
    expect(cancelledEvents[0]).toEqual({ identity, reason: 'manual_edit' });

    const manualCancelRender = render(Composer, {
      props: { store, snapshot: makeSnapshot() },
    });
    expect(manualCancelRender.body).toContain('data-testid="composer-ai-cancelled-manual-note"');
    expect(manualCancelRender.body).toMatch(/data-testid="composer-ai-adopt-button"[^>]*disabled/);

    // 迟到旧帧与终态帧一律静默丢弃，绝不覆盖用户手改内容或旧预览缓冲
    const bufferSnapshot = store.streamBuffer;
    expect(
      store.applyStreamFrame({
        kind: 'delta',
        requestId: 'ai-req-100',
        operationId: 'op-ai-100',
        seq: 3,
        chunk: ' LATE CHUNK MUST BE DROPPED',
      }),
    ).toBe(false);
    expect(
      store.applyStreamFrame({
        kind: 'completed',
        requestId: 'ai-req-100',
        operationId: 'op-ai-100',
        seq: 4,
        stateVersion: 5,
      }),
    ).toBe(false);
    expect(store.subject).toBe('manual override subject');
    expect(store.body).toBe('user original body');
    expect(store.streamBuffer).toBe(bufferSnapshot);

    // 放弃预览保留原手改草稿
    store.dismissAiPreview();
    expect(store.streamPhase).toBe('idle');
    expect(store.previewSubject).toBe('');
    expect(store.subject).toBe('manual override subject');
    expect(store.body).toBe('user original body');

    // 再次发起流式预览并显式采纳到草稿
    const nextId: AiStreamIdentity = {
      requestId: 'ai-req-101',
      operationId: 'op-ai-101',
      repoId: 'repo-10d2',
      indexVersion: 3,
      draftRevision: store.draftRevision,
    };
    expect(store.beginAiStream(nextId)).toBe(true);
    expect(
      store.applyStreamFrame({
        kind: 'delta',
        requestId: 'ai-req-101',
        operationId: 'op-ai-101',
        seq: 1,
        chunk: '```gitcommit\nrefactor: adopt ai preview\n\nBody adopted cleanly.\n```',
      }),
    ).toBe(true);
    expect(
      store.applyStreamFrame({
        kind: 'completed',
        requestId: 'ai-req-101',
        operationId: 'op-ai-101',
        seq: 2,
        stateVersion: 5,
      }),
    ).toBe(true);

    const revBeforeAdopt = store.draftRevision;
    expect(store.canAdoptPreview).toBe(true);
    expect(store.adoptAiPreview()).toBe(true);
    expect(store.subject).toBe('refactor: adopt ai preview');
    expect(store.body).toBe('Body adopted cleanly.');
    expect(store.draftRevision).toBe(revBeforeAdopt + 1);
    expect(store.streamPhase).toBe('idle');
  });

  it('P2-03 已取消、已失败、indexVersion 变化、手改、amend 切换或换仓后的 AI 预览一律禁止采纳', () => {
    const startAndComplete = (
      store: ReturnType<typeof createDraftStore>,
      reqId: string,
      indexVersion: number,
    ) => {
      expect(
        store.beginAiStream({
          requestId: reqId,
          operationId: `op-${reqId}`,
          repoId: store.repoId ?? 'repo-p203',
          indexVersion,
          draftRevision: store.draftRevision,
        }),
      ).toBe(true);
      expect(
        store.applyStreamFrame({
          kind: 'delta',
          requestId: reqId,
          operationId: `op-${reqId}`,
          seq: 1,
          chunk: 'feat: generated preview\n\nGenerated body.',
        }),
      ).toBe(true);
      expect(
        store.applyStreamFrame({
          kind: 'completed',
          requestId: reqId,
          operationId: `op-${reqId}`,
          seq: 2,
          stateVersion: 10,
        }),
      ).toBe(true);
      expect(store.canAdoptPreview).toBe(true);
    };

    // 1. completed 后 indexVersion 从 1 变为 2（P2-03 原始反例）
    const storeIndex = createDraftStore('repo-p203');
    storeIndex.setSubject('user draft v1');
    startAndComplete(storeIndex, 'p203-idx', 1);
    storeIndex.onIndexVersionChanged(2);
    expect(storeIndex.previewInvalidated).toBe(true);
    expect(storeIndex.canAdoptPreview).toBe(false);
    expect(storeIndex.adoptAiPreview()).toBe(false);
    expect(storeIndex.acceptPreview()).toBe(false);
    expect(storeIndex.subject).toBe('user draft v1');

    const invalidatedRender = render(Composer, {
      props: {
        store: storeIndex,
        snapshot: makeSnapshot({ repoId: 'repo-p203', indexVersion: 2 }),
      },
    });
    expect(invalidatedRender.body).toContain('data-testid="composer-ai-preview-invalidated-note"');
    expect(invalidatedRender.body).toMatch(/data-testid="composer-ai-adopt-button"[^>]*disabled/);

    // 2. completed 后手动修改草稿
    const storeManual = createDraftStore('repo-p203');
    storeManual.setSubject('initial draft');
    startAndComplete(storeManual, 'p203-manual', 1);
    storeManual.setBody('user typed body');
    expect(storeManual.previewInvalidated).toBe(true);
    expect(storeManual.canAdoptPreview).toBe(false);
    expect(storeManual.adoptAiPreview()).toBe(false);
    expect(storeManual.subject).toBe('initial draft');
    expect(storeManual.body).toBe('user typed body');

    // 3. completed 后切换 amend 模式
    const storeAmend = createDraftStore('repo-p203');
    storeAmend.setSubject('draft before amend toggle');
    startAndComplete(storeAmend, 'p203-amend', 1);
    storeAmend.setAmend(true);
    expect(storeAmend.previewInvalidated).toBe(true);
    expect(storeAmend.canAdoptPreview).toBe(false);
    expect(storeAmend.adoptAiPreview()).toBe(false);
    expect(storeAmend.subject).toBe('draft before amend toggle');

    // 4. 用户取消流式预览后禁止采纳
    const storeCancelled = createDraftStore('repo-p203');
    storeCancelled.setSubject('draft before cancel');
    expect(
      storeCancelled.beginAiStream({
        requestId: 'p203-cancel',
        operationId: 'op-p203-cancel',
        repoId: 'repo-p203',
        indexVersion: 1,
        draftRevision: storeCancelled.draftRevision,
      }),
    ).toBe(true);
    storeCancelled.applyStreamFrame({
      kind: 'delta',
      requestId: 'p203-cancel',
      operationId: 'op-p203-cancel',
      seq: 1,
      chunk: 'partial cancelled preview',
    });
    storeCancelled.cancelAiStream('user_cancel');
    expect(storeCancelled.canAdoptPreview).toBe(false);
    expect(storeCancelled.adoptAiPreview()).toBe(false);
    expect(storeCancelled.acceptPreview()).toBe(false);
    expect(storeCancelled.subject).toBe('draft before cancel');

    // 5. 流式失败后禁止采纳部分缓冲内容
    const storeFailed = createDraftStore('repo-p203');
    storeFailed.setSubject('draft before fail');
    expect(
      storeFailed.beginAiStream({
        requestId: 'p203-fail',
        operationId: 'op-p203-fail',
        repoId: 'repo-p203',
        indexVersion: 1,
        draftRevision: storeFailed.draftRevision,
      }),
    ).toBe(true);
    storeFailed.applyStreamFrame({
      kind: 'delta',
      requestId: 'p203-fail',
      operationId: 'op-p203-fail',
      seq: 1,
      chunk: 'partial leaked/failed text',
    });
    storeFailed.applyStreamFrame({
      kind: 'failed',
      requestId: 'p203-fail',
      operationId: 'op-p203-fail',
      seq: 2,
      error: {
        code: 'Internal',
        message: 'stream aborted',
        retryable: true,
        details: null,
      },
    });
    expect(storeFailed.canAdoptPreview).toBe(false);
    expect(storeFailed.adoptAiPreview()).toBe(false);
    expect(storeFailed.subject).toBe('draft before fail');

    // 6. 换仓后预览被清除且不可采纳
    const storeSwitch = createDraftStore('repo-a');
    storeSwitch.setSubject('draft A');
    startAndComplete(storeSwitch, 'p203-switch', 1);
    storeSwitch.resetForRepoSwitch('repo-b', 1);
    expect(storeSwitch.canAdoptPreview).toBe(false);
    expect(storeSwitch.adoptAiPreview()).toBe(false);
    expect(storeSwitch.subject).toBe('');
  });

  it('P2-11 维护本地单调递增会话代际，拒绝复用历史 requestId 且永久作废旧会话回调闭包', () => {
    const store = createDraftStore('repo-p211');
    const reusedIdentity: AiStreamIdentity = {
      requestId: 'req-p211-dup',
      operationId: 'op-p211-dup',
      repoId: 'repo-p211',
      indexVersion: 2,
      draftRevision: store.draftRevision,
    };

    // 1. 启动第一轮会话、收到 seq=1 后取消
    expect(store.beginAiStream(reusedIdentity)).toBe(true);
    const gen1 = store.streamSessionGeneration;
    const handler1 = store.createSessionFrameHandler();
    expect(gen1).toBe(1);

    expect(
      handler1({
        kind: 'delta',
        requestId: 'req-p211-dup',
        operationId: 'op-p211-dup',
        seq: 1,
        chunk: 'old session chunk 1',
      }),
    ).toBe(true);

    store.cancelAiStream('user_cancel');

    // 2. P2-11 反例：尝试复用相同 requestId 重启必须被拒绝，旧请求迟到 seq=2 绝不可进入
    expect(store.beginAiStream(reusedIdentity)).toBe(false);
    expect(
      store.applyStreamFrame({
        kind: 'delta',
        requestId: 'req-p211-dup',
        operationId: 'op-p211-dup',
        seq: 2,
        chunk: 'OLD_LATE_FRAME_POISON',
      }),
    ).toBe(false);

    // 3. 签发全新身份开启第二轮会话：本地代际严格递增，旧闭包 handler1 与旧代际帧永久被拒绝
    const freshIdentity = store.issueAiStreamIdentity({ indexVersion: 2 });
    expect(freshIdentity).not.toBeNull();
    if (freshIdentity === null) {
      throw new Error('Expected issueAiStreamIdentity to return a fresh identity');
    }
    expect(freshIdentity.requestId).not.toBe(reusedIdentity.requestId);
    expect(store.beginAiStream(freshIdentity)).toBe(true);
    const gen2 = store.streamSessionGeneration;
    const handler2 = store.createSessionFrameHandler();
    expect(gen2).toBeGreaterThan(gen1);

    // 即使旧闭包伪造新会话的 requestId/operationId，仍因绑定旧代际 gen1 而被拒绝
    expect(
      handler1({
        kind: 'delta',
        requestId: freshIdentity.requestId,
        operationId: freshIdentity.operationId,
        seq: 1,
        chunk: 'STALE_CLOSURE_POISON',
      }),
    ).toBe(false);
    expect(
      store.applyStreamFrame(
        {
          kind: 'delta',
          requestId: freshIdentity.requestId,
          operationId: freshIdentity.operationId,
          seq: 1,
          chunk: 'STALE_GEN_EXPLICIT',
        },
        { sessionGeneration: gen1 },
      ),
    ).toBe(false);

    // 仅新会话闭包 handler2 可正常喂入
    expect(
      handler2({
        kind: 'delta',
        requestId: freshIdentity.requestId,
        operationId: freshIdentity.operationId,
        seq: 1,
        chunk: 'feat: fresh session output',
      }),
    ).toBe(true);
    expect(store.previewSubject).toBe('feat: fresh session output');
  });
});

describe('10D.2 换仓/Index 变更阻断与乱序/错 ID/终态后残帧丢弃（a12）', () => {
  it('resetForRepoSwitch 与 onIndexVersionChanged 立即作废在途流并阻断全部迟到旧帧', () => {
    const store = createDraftStore('repo-a');
    store.setSubject('repo-a draft');

    const reasons: AiStreamCancelReason[] = [];
    expect(
      store.beginAiStream(
        {
          requestId: 'req-repo-a',
          operationId: 'op-repo-a',
          repoId: 'repo-a',
          indexVersion: 2,
          draftRevision: store.draftRevision,
        },
        (_id, reason) => {
          reasons.push(reason);
        },
      ),
    ).toBe(true);

    // Index 变更立即中止旧流且保留用户草稿
    store.onIndexVersionChanged(3);
    expect(reasons).toEqual(['index_changed']);
    expect(store.streamPhase).toBe('cancelled');
    expect(store.terminalSeen).toBe(true);
    expect(store.subject).toBe('repo-a draft');
    expect(
      store.applyStreamFrame({
        kind: 'delta',
        requestId: 'req-repo-a',
        operationId: 'op-repo-a',
        seq: 1,
        chunk: 'stale index delta',
      }),
    ).toBe(false);
    expect(store.streamBuffer).toBe('');

    // 启动新一轮（indexVersion: 3）后立即换仓到 repo-b
    expect(
      store.beginAiStream(
        {
          requestId: 'req-repo-a-v3',
          operationId: 'op-repo-a-v3',
          repoId: 'repo-a',
          indexVersion: 3,
          draftRevision: store.draftRevision,
        },
        (_id, reason) => {
          reasons.push(reason);
        },
      ),
    ).toBe(true);
    expect(
      store.applyStreamFrame({
        kind: 'delta',
        requestId: 'req-repo-a-v3',
        operationId: 'op-repo-a-v3',
        seq: 1,
        chunk: 'partial from repo-a',
      }),
    ).toBe(true);

    store.resetForRepoSwitch('repo-b');
    expect(reasons).toEqual(['index_changed', 'repo_switch']);
    expect(store.repoId).toBe('repo-b');
    expect(store.streamPhase).toBe('idle');
    expect(store.activeStream).toBeNull();
    expect(store.streamBuffer).toBe('');
    expect(store.subject).toBe('');

    // repo-a 旧帧绝不可回写 repo-b
    expect(
      store.applyStreamFrame(
        {
          kind: 'delta',
          requestId: 'req-repo-a-v3',
          operationId: 'op-repo-a-v3',
          seq: 2,
          chunk: 'cross-repo poison',
        },
        { currentRepoId: 'repo-b', currentIndexVersion: 1 },
      ),
    ).toBe(false);
    expect(store.streamBuffer).toBe('');
    expect(store.previewSubject).toBe('');

    // 切回 repo-a 确认 A 仓原稿仍然完整保留
    store.resetForRepoSwitch('repo-a');
    expect(store.subject).toBe('repo-a draft');
  });

  it('乱序 seq、非匹配 requestId/operationId、外部上下文过期与终态后残帧全部静默丢弃', () => {
    const store = createDraftStore('repo-guard');
    expect(
      store.beginAiStream({
        requestId: 'req-g1',
        operationId: 'op-g1',
        repoId: 'repo-guard',
        indexVersion: 10,
        draftRevision: store.draftRevision,
      }),
    ).toBe(true);

    // 正常 seq=2 接收
    expect(
      store.applyStreamFrame({
        kind: 'delta',
        requestId: 'req-g1',
        operationId: 'op-g1',
        seq: 2,
        chunk: 'feat: ',
      }),
    ).toBe(true);

    // 乱序（seq=1）与重复（seq=2）静默丢弃
    expect(
      store.applyStreamFrame({
        kind: 'delta',
        requestId: 'req-g1',
        operationId: 'op-g1',
        seq: 1,
        chunk: 'OUT_OF_ORDER',
      }),
    ).toBe(false);
    expect(
      store.applyStreamFrame({
        kind: 'delta',
        requestId: 'req-g1',
        operationId: 'op-g1',
        seq: 2,
        chunk: 'DUPLICATE_SEQ',
      }),
    ).toBe(false);

    // 错误 requestId 或错误 operationId 静默丢弃
    expect(
      store.applyStreamFrame({
        kind: 'delta',
        requestId: 'req-wrong',
        operationId: 'op-g1',
        seq: 3,
        chunk: 'WRONG_REQ',
      }),
    ).toBe(false);
    expect(
      store.applyStreamFrame({
        kind: 'delta',
        requestId: 'req-g1',
        operationId: 'op-wrong',
        seq: 3,
        chunk: 'WRONG_OP',
      }),
    ).toBe(false);

    // 外部上下文 repoId / indexVersion 不匹配时静默丢弃
    expect(
      store.applyStreamFrame(
        {
          kind: 'delta',
          requestId: 'req-g1',
          operationId: 'op-g1',
          seq: 3,
          chunk: 'WRONG_CTX_REPO',
        },
        { currentRepoId: 'repo-other', currentIndexVersion: 10 },
      ),
    ).toBe(false);
    expect(
      store.applyStreamFrame(
        {
          kind: 'delta',
          requestId: 'req-g1',
          operationId: 'op-g1',
          seq: 3,
          chunk: 'WRONG_CTX_INDEX',
        },
        { currentRepoId: 'repo-guard', currentIndexVersion: 11 },
      ),
    ).toBe(false);

    // 合法 seq=3 与 completed seq=4
    expect(
      store.applyStreamFrame(
        {
          kind: 'delta',
          requestId: 'req-g1',
          operationId: 'op-g1',
          seq: 3,
          chunk: 'strict frame guard',
        },
        { currentRepoId: 'repo-guard', currentIndexVersion: 10 },
      ),
    ).toBe(true);
    expect(
      store.applyStreamFrame({
        kind: 'completed',
        requestId: 'req-g1',
        operationId: 'op-g1',
        seq: 4,
        stateVersion: 12,
      }),
    ).toBe(true);
    expect(store.streamPhase).toBe('completed');
    expect(store.terminalSeen).toBe(true);

    // 终态后的 delta、重复 completed、迟到 failed/cancelled 全部静默丢弃
    const postTerminalFrames: IpcStreamFrame[] = [
      {
        kind: 'delta',
        requestId: 'req-g1',
        operationId: 'op-g1',
        seq: 5,
        chunk: 'LATE_DELTA',
      },
      {
        kind: 'completed',
        requestId: 'req-g1',
        operationId: 'op-g1',
        seq: 6,
        stateVersion: 13,
      },
      {
        kind: 'failed',
        requestId: 'req-g1',
        operationId: 'op-g1',
        seq: 7,
        error: {
          code: 'Internal',
          message: 'late failure must be ignored',
          retryable: false,
          details: null,
        },
      },
      {
        kind: 'cancelled',
        requestId: 'req-g1',
        operationId: 'op-g1',
        seq: 8,
      },
    ];

    for (const frame of postTerminalFrames) {
      expect(store.applyStreamFrame(frame)).toBe(false);
    }
    expect(store.streamPhase).toBe('completed');
    expect(store.streamError).toBeNull();
    expect(store.previewSubject).toBe('feat: strict frame guard');
    expect(store.lastSeq).toBe(4);
  });
});

describe('10D.2 P1-22 Rust→TS 真实共享契约流事件回放测试（a12 / Q10）', () => {
  it('读取 tests/fixtures/contracts/10d-ai-stream-replay.json 并逐案逐帧回放，断言身份、seq、唯一终态、嵌套围栏、零明文密钥与保稿禁采纳', () => {
    const replayContractPath = path.join(
      REPO_ROOT,
      'tests/fixtures/contracts/10d-ai-stream-replay.json',
    );
    expect(fs.existsSync(replayContractPath)).toBe(true);

    const rawContract = fs.readFileSync(replayContractPath, 'utf8');
    const doc = JSON.parse(rawContract) as ReplayContractDocument;

    expect(doc.schemaVersion).toBe(1);
    expect(Array.isArray(doc.cases)).toBe(true);
    expect(doc.cases.length).toBeGreaterThanOrEqual(3);

    const seenCaseIds = new Set<string>();

    for (const replayCase of doc.cases) {
      expect(replayCase.id.trim().length).toBeGreaterThan(0);
      expect(seenCaseIds.has(replayCase.id)).toBe(false);
      seenCaseIds.add(replayCase.id);

      expect(Array.isArray(replayCase.frames)).toBe(true);
      expect(replayCase.frames.length).toBeGreaterThan(0);

      // 校验契约帧自身结构：全部符合 IpcStreamFrame、严格递增 seq、双 ID 对齐且恰有唯一终态帧在末尾
      let prevSeq = 0;
      const terminalIndices: number[] = [];
      for (let i = 0; i < replayCase.frames.length; i += 1) {
        const rawFrame = replayCase.frames[i];
        expect(isIpcStreamFrame(rawFrame)).toBe(true);
        const frame = rawFrame as IpcStreamFrame;

        expect(frame.seq).toBeGreaterThan(prevSeq);
        prevSeq = frame.seq;

        const frameRequestId =
          frame.kind === 'progress' ? (frame.requestId ?? null) : frame.requestId;
        expect(frameRequestId).toBe(replayCase.identity.requestId);
        expect(frame.operationId).toBe(replayCase.identity.operationId);

        if (
          frame.kind === 'completed' ||
          frame.kind === 'failed' ||
          frame.kind === 'cancelled'
        ) {
          terminalIndices.push(i);
        }
      }

      expect(terminalIndices).toEqual([replayCase.frames.length - 1]);

      const serializedFrames = JSON.stringify(replayCase.frames);
      for (const forbidden of replayCase.forbiddenSubstrings ?? []) {
        expect(serializedFrames).not.toContain(forbidden);
      }

      // 分别验证 replayStreamFramesJson 与 replayStreamFrames 两条入口 100% 一致
      const storeFromJson = createDraftStore({
        repoId: replayCase.identity.repoId,
        indexVersion: replayCase.identity.indexVersion,
        initialSubject: replayCase.initialDraft.subject,
        initialBody: replayCase.initialDraft.body,
        initialDraftRevision: replayCase.identity.draftRevision,
      });
      expect(storeFromJson.beginAiStream(replayCase.identity)).toBe(true);

      const frameContext = {
        currentRepoId: replayCase.identity.repoId,
        currentIndexVersion: replayCase.identity.indexVersion,
        currentDraftRevision: replayCase.identity.draftRevision,
      };
      const jsonResults = storeFromJson.replayStreamFramesJson(
        serializedFrames,
        frameContext,
      );
      expect(jsonResults).toEqual(replayCase.frames.map(() => true));

      const storeFromArray = createDraftStore({
        repoId: replayCase.identity.repoId,
        indexVersion: replayCase.identity.indexVersion,
        initialSubject: replayCase.initialDraft.subject,
        initialBody: replayCase.initialDraft.body,
        initialDraftRevision: replayCase.identity.draftRevision,
      });
      expect(storeFromArray.beginAiStream(replayCase.identity)).toBe(true);
      const arrayResults = storeFromArray.replayStreamFrames(
        replayCase.frames,
        frameContext,
      );
      expect(arrayResults).toEqual(jsonResults);

      // 终态、seq 与解析结果逐字符断言
      expect(storeFromJson.streamPhase).toBe(replayCase.expected.terminalKind);
      expect(storeFromJson.terminalSeen).toBe(true);
      expect(storeFromArray.streamPhase).toBe(storeFromJson.streamPhase);
      expect(storeFromArray.previewSubject).toBe(storeFromJson.previewSubject);
      expect(storeFromArray.previewBody).toBe(storeFromJson.previewBody);

      if (replayCase.expected.lastSeq !== undefined) {
        expect(storeFromJson.lastSeq).toBe(replayCase.expected.lastSeq);
      } else {
        expect(storeFromJson.lastSeq).toBe(prevSeq);
      }

      if (replayCase.expected.subject !== undefined) {
        expect(storeFromJson.previewSubject).toBe(replayCase.expected.subject);
      }
      if (replayCase.expected.body !== undefined) {
        expect(storeFromJson.previewBody).toBe(replayCase.expected.body);
      }
      if (replayCase.expected.errorCode !== undefined) {
        expect(storeFromJson.streamError?.code).toBe(replayCase.expected.errorCode);
      }

      // 无论成功、取消还是失败，未显式采纳前绝不覆盖用户原草稿
      if (replayCase.expected.preservesUserDraft) {
        expect(storeFromJson.subject).toBe(replayCase.initialDraft.subject);
        expect(storeFromJson.body).toBe(replayCase.initialDraft.body);
      }

      // Q10 零明文密钥泄露校验
      const combinedObservableText = [
        storeFromJson.streamBuffer,
        storeFromJson.previewSubject,
        storeFromJson.previewBody,
        storeFromJson.streamError?.message ?? '',
        JSON.stringify(storeFromJson.streamError?.details ?? null),
      ].join('\n');
      for (const forbidden of replayCase.forbiddenSubstrings ?? []) {
        expect(combinedObservableText).not.toContain(forbidden);
      }

      // 终态后迟到残帧一律丢弃
      expect(
        storeFromJson.applyStreamFrame({
          kind: 'delta',
          requestId: replayCase.identity.requestId,
          operationId: replayCase.identity.operationId,
          seq: storeFromJson.lastSeq + 1,
          chunk: 'POST_TERMINAL_MUST_DROP',
        }),
      ).toBe(false);

      // 采纳门控校验：取消/失败/显式不可采纳必须返回 false 且保留原稿；有效完成允许显式采纳
      const shouldAllowAdopt =
        replayCase.expected.canAdoptPreview ??
        replayCase.expected.terminalKind === 'completed';

      expect(storeFromJson.canAdoptPreview).toBe(shouldAllowAdopt);
      if (!shouldAllowAdopt) {
        expect(storeFromJson.adoptAiPreview()).toBe(false);
        expect(storeFromJson.acceptPreview()).toBe(false);
        expect(storeFromJson.subject).toBe(replayCase.initialDraft.subject);
        expect(storeFromJson.body).toBe(replayCase.initialDraft.body);
      } else {
        expect(storeFromJson.adoptAiPreview()).toBe(true);
        if (replayCase.expected.subject !== undefined) {
          expect(storeFromJson.subject).toBe(replayCase.expected.subject);
        }
        if (replayCase.expected.body !== undefined) {
          expect(storeFromJson.body).toBe(replayCase.expected.body);
        }
      }
    }
  });

  it('校验共享契约金样 tests/fixtures/contracts/ipc-golden.json 的全部 streamFrames 及非法 JSON 错误处理', () => {
    const goldenRaw = fs.readFileSync(
      path.join(REPO_ROOT, 'tests/fixtures/contracts/ipc-golden.json'),
      'utf8',
    );
    const goldenDoc = JSON.parse(goldenRaw) as { streamFrames: unknown[] };
    expect(goldenDoc.streamFrames).toHaveLength(5);
    for (const frame of goldenDoc.streamFrames) {
      expect(isIpcStreamFrame(frame)).toBe(true);
    }

    const storeGolden = createDraftStore('repo-1');
    expect(
      storeGolden.beginAiStream({
        requestId: 'ai-1',
        operationId: 'op-ai-1',
        repoId: 'repo-1',
        indexVersion: 3,
        draftRevision: storeGolden.draftRevision,
      }),
    ).toBe(true);
    // 金样中仅 index 1 (delta ai-1/op-ai-1) 与 index 2 (completed ai-1/op-ai-1) 匹配当前流，其余 3 帧异 ID 全部被过滤
    expect(
      storeGolden.replayStreamFramesJson(JSON.stringify(goldenDoc.streamFrames)),
    ).toEqual([false, true, true, false, false]);
    expect(storeGolden.streamPhase).toBe('completed');
    expect(storeGolden.streamBuffer).toBe('feat: ');

    // 非法 JSON 抛出结构化 SerializationError
    let invalidJsonError: unknown = null;
    try {
      storeGolden.replayStreamFramesJson('{not valid json');
    } catch (err) {
      invalidJsonError = err;
    }
    expect(invalidJsonError).toMatchObject({ code: 'SerializationError' });

    let nonArrayError: unknown = null;
    try {
      storeGolden.replayStreamFramesJson('{"kind":"delta"}');
    } catch (err) {
      nonArrayError = err;
    }
    expect(nonArrayError).toMatchObject({ code: 'SerializationError' });
  });
});
