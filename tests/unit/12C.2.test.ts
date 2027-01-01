// M1.2 Wave 3B（12C.2）History 右键菜单（严禁 Cherry-pick）、Revert（含合并 mainline & noCommit）、Reset（Hard 强制确认）与进行中 Revert 横幅单测
import { afterEach, describe, expect, it, vi } from 'vitest';
import { render } from 'svelte/server';
import {
  IPC_COMMANDS,
  setIpcTransportAdapter,
  type CommandError,
  type CommitSummaryEntry,
  type IpcTransportAdapter,
  type RepoSnapshot,
  type ResetCommitRequest,
  type ResetCommitResponse,
  type RevertAbortRequest,
  type RevertCommitRequest,
  type RevertCommitResponse,
  type RevertContinueRequest,
} from '$lib/ipc';
import { repoStore } from '$stores/repo.svelte';
import {
  captureRevertAbortBaseline,
  createHistoryOperations,
} from '../../src/app/history-operations';
import { createRepoOperationState } from '../../src/app/repo-operation-state.svelte';
import type { ShellNoticeInput } from '../../src/app/branch-operation-feedback';
import ShellNotices from '../../src/app/ShellNotices.svelte';
import { createActivityController } from '../../src/components/toolbar/Activity.controller';
import {
  buildHistoryContextMenuItems,
  computeHistoryMenuPosition,
  copyCommitShaToClipboard,
  generateHistoryMenuToken,
} from '../../src/components/commit-list/history-menu-model';
import HistoryMenu from '../../src/components/commit-list/HistoryMenu.svelte';
import RevertAbortConfirmDialog from '../../src/components/commit-list/RevertAbortConfirmDialog.svelte';
import {
  compileClientSvelteComponent,
  createInMemorySvelteRenderer,
  flushMicrotasks,
  flushSync,
  mount,
  unmount,
} from '../ui/a-shared';

const OID_HEAD = '1'.repeat(40);
const OID_TARGET = '2'.repeat(40);
const OID_PARENT_1 = '3'.repeat(40);
const OID_PARENT_2 = '4'.repeat(40);
const OID_CREATED = '5'.repeat(40);

function makeCommitEntry(
  overrides: Partial<CommitSummaryEntry> = {},
): CommitSummaryEntry {
  const parentOids = overrides.parentOids ?? [OID_PARENT_1];
  return {
    oid: OID_TARGET,
    shortOid: OID_TARGET.slice(0, 7),
    subject: 'feat: 新增登录校验逻辑',
    authorName: 'Alice',
    authorEmail: 'alice@example.com',
    authorTimestampSec: 1_710_000_000,
    committerTimestampSec: 1_710_000_000,
    parentOids,
    refBadges: ['main'],
    isHead: false,
    isMerge: parentOids.length > 1,
    isRoot: parentOids.length === 0,
    ...overrides,
  };
}

function makeSnapshot(overrides: Partial<RepoSnapshot> = {}): RepoSnapshot {
  return {
    repoId: 'repo-hist-1',
    worktreePath: '/tmp/repo-hist-1',
    gitDirPath: '/tmp/repo-hist-1/.git',
    stateVersion: 10,
    indexVersion: 4,
    headKind: 'Normal',
    headBranch: 'main',
    headOid: OID_HEAD,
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

function makeStubActivity() {
  return createActivityController();
}

afterEach(() => {
  setIpcTransportAdapter(null);
  repoStore.reset();
  vi.restoreAllMocks();
});

describe('12C.2 History 右键菜单（严禁 Cherry-pick 发起入口）', () => {
  it('菜单模型与组件渲染严格不含任何 Cherry-pick 发起入口，且在恢复锁或进行中操作时禁用写项', () => {
    const entry = makeCommitEntry();
    const items = buildHistoryContextMenuItems({
      entry,
      hasActiveRepo: true,
      headKind: 'Normal',
      operationKind: 'None',
      hasCheckoutHandler: true,
      hasNewBranchHandler: true,
      hasRevertHandler: true,
      hasResetHandler: true,
    });

    // 显式红线断言：零 Cherry-pick 入口
    for (const item of items) {
      expect(item.id.toLowerCase()).not.toContain('cherry');
      expect(item.label.toLowerCase()).not.toContain('cherry');
      expect((item.description ?? '').toLowerCase()).not.toContain('cherry');
    }
    expect(items.map((i) => i.id)).toEqual([
      'copy_sha',
      'checkout_commit',
      'new_branch_from_commit',
      'new_tag_from_commit',
      'revert_commit',
      'reset_to_commit',
    ]);
    expect(items.find((i) => i.id === 'new_tag_from_commit')?.disabled).toBe(true);
    expect(items.find((i) => i.id === 'revert_commit')?.disabled).toBe(false);
    expect(items.find((i) => i.id === 'reset_to_commit')?.disabled).toBe(false);

    const rendered = render(HistoryMenu, {
      props: {
        contextMenu: {
          menuToken: generateHistoryMenuToken(),
          repoId: 'repo-hist-1',
          entry,
          rowIndex: 0,
          clientX: 120,
          clientY: 160,
        },
        items,
        onAction: () => {},
        onKeyDown: () => {},
        onMenuElementChange: () => {},
      },
    });
    expect(rendered.body.toLowerCase()).not.toContain('cherry');
    expect(rendered.body).toContain('Revert 此提交');
    expect(rendered.body).toContain('Reset 到此提交');

    // 恢复锁生效期间仅保留纯只读 Copy SHA 可用，写项一律禁用
    const lockedItems = buildHistoryContextMenuItems({
      entry,
      hasActiveRepo: true,
      headKind: 'Normal',
      operationKind: 'None',
      needsRecovery: true,
      recoveryReason: '写后重扫失败，请先刷新恢复',
      hasCheckoutHandler: true,
      hasNewBranchHandler: true,
      hasRevertHandler: true,
      hasResetHandler: true,
    });
    expect(lockedItems.find((i) => i.id === 'copy_sha')?.disabled).toBe(false);
    expect(lockedItems.find((i) => i.id === 'revert_commit')?.disabled).toBe(true);
    expect(lockedItems.find((i) => i.id === 'reset_to_commit')?.disabled).toBe(true);

    // 视口边界自动翻转与复制 SHA 验证
    const pos = computeHistoryMenuPosition(
      { clientX: 1260, clientY: 780 },
      { items, viewportWidth: 1280, viewportHeight: 800 },
    );
    expect(pos?.flippedX).toBe(true);
    expect(pos?.flippedY).toBe(true);
  });

  it('copyCommitShaToClipboard 写入完整 40 位提交哈希', async () => {
    let copied = '';
    const ok = await copyCommitShaToClipboard(OID_TARGET, async (text) => {
      copied = text;
    });
    expect(ok).toBe(true);
    expect(copied).toBe(OID_TARGET);
  });
});

describe('12C.2 RevertDialog 与 ResetDialog 交互（合并提交 mainline、Hard 强制二次确认）', () => {
  it('RevertDialog：非合并提交绝不显示也不传递 mainline；合并提交要求并正确传递 mainline 与 noCommit', async () => {
    // 1. 非合并提交
    const host1 = createInMemorySvelteRenderer();
    const restore1 = host1.installDomGlobals();
    const ClientRevertDialog1 = await compileClientSvelteComponent(
      'src/components/commit-list/RevertDialog.svelte',
      host1.renderer,
    );
    const root1 = host1.createHostRoot();
    const normalPayloads: Array<{
      targetCommitOid: string;
      parentCount: number;
      mainline?: number;
      noCommit: boolean;
    }> = [];
    const mounted1 = mount(ClientRevertDialog1, {
      target: root1,
      renderer: host1.renderer,
      props: {
        entry: makeCommitEntry({ parentOids: [OID_PARENT_1] }),
        headOid: OID_HEAD,
        onCancel: () => {},
        onConfirm: (payload: {
          targetCommitOid: string;
          parentCount: number;
          mainline?: number;
          noCommit: boolean;
        }) => {
          normalPayloads.push(payload);
        },
      },
    });
    try {
      await flushMicrotasks(4);
      flushSync();
      expect(host1.findByTestId(root1, 'revert-mainline-group')).toBeNull();
      host1.dispatchEvent(host1.findByTestId(root1, 'revert-dialog')!, 'submit');
      await flushMicrotasks(4);
      expect(normalPayloads).toHaveLength(1);
      expect('mainline' in normalPayloads[0]).toBe(false);
      expect(normalPayloads[0]?.noCommit).toBe(false);
    } finally {
      await unmount(mounted1);
      restore1();
    }

    // 2. 合并提交（2 个父节点）选择 mainline=2 且勾选 noCommit
    const host2 = createInMemorySvelteRenderer();
    const restore2 = host2.installDomGlobals();
    const ClientRevertDialog2 = await compileClientSvelteComponent(
      'src/components/commit-list/RevertDialog.svelte',
      host2.renderer,
    );
    const root2 = host2.createHostRoot();
    const mergePayloads: Array<{
      targetCommitOid: string;
      parentCount: number;
      mainline?: number;
      noCommit: boolean;
    }> = [];
    const mounted2 = mount(ClientRevertDialog2, {
      target: root2,
      renderer: host2.renderer,
      props: {
        entry: makeCommitEntry({ parentOids: [OID_PARENT_1, OID_PARENT_2] }),
        headOid: OID_HEAD,
        onCancel: () => {},
        onConfirm: (payload: {
          targetCommitOid: string;
          parentCount: number;
          mainline?: number;
          noCommit: boolean;
        }) => {
          mergePayloads.push(payload);
        },
      },
    });
    try {
      await flushMicrotasks(4);
      flushSync();
      expect(host2.findByTestId(root2, 'revert-mainline-group')).not.toBeNull();
      host2.dispatchEvent(host2.findByTestId(root2, 'revert-mainline-radio-2')!, 'change');
      host2.dispatchEvent(host2.findByTestId(root2, 'revert-no-commit-checkbox')!, 'change', {
        currentTarget: { checked: true },
        target: { checked: true },
      });
      await flushMicrotasks(4);
      flushSync();

      host2.dispatchEvent(host2.findByTestId(root2, 'revert-dialog')!, 'submit');
      await flushMicrotasks(4);
      expect(mergePayloads).toEqual([
        {
          targetCommitOid: OID_TARGET,
          parentCount: 2,
          mainline: 2,
          noCommit: true,
        },
      ]);
    } finally {
      await unmount(mounted2);
      restore2();
    }
  });

  it('ResetDialog：Hard 模式强制显式高危确认，未勾选时禁用确认且切回 Soft/Mixed 自动复位勾选', async () => {
    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const ClientResetDialog = await compileClientSvelteComponent(
      'src/components/commit-list/ResetDialog.svelte',
      host.renderer,
    );
    const root = host.createHostRoot();
    const confirmPayloads: Array<{
      targetCommitOid: string;
      mode: 'Soft' | 'Mixed' | 'Hard';
      confirmHardReset: boolean;
    }> = [];

    const mounted = mount(ClientResetDialog, {
      target: root,
      renderer: host.renderer,
      props: {
        entry: makeCommitEntry(),
        headOid: OID_HEAD,
        headBranch: 'main',
        dirtyCount: 3,
        onCancel: () => {},
        onConfirm: (payload: {
          targetCommitOid: string;
          mode: 'Soft' | 'Mixed' | 'Hard';
          confirmHardReset: boolean;
        }) => {
          confirmPayloads.push(payload);
        },
      },
    });

    try {
      await flushMicrotasks(4);
      flushSync();

      // 默认 Mixed 模式可直接确认且无高危确认框
      expect(host.findByTestId(root, 'reset-hard-warning')).toBeNull();
      expect(host.findByTestId(root, 'reset-confirm-btn')!.getAttribute('disabled')).toBeNull();

      // 切换至 Hard 模式 -> 展示高危警示并强制禁用提交按钮
      host.dispatchEvent(host.findByTestId(root, 'reset-mode-hard')!, 'change');
      await flushMicrotasks(4);
      flushSync();
      expect(host.findByTestId(root, 'reset-hard-warning')).not.toBeNull();
      expect(host.findByTestId(root, 'reset-confirm-btn')!.getAttribute('disabled')).not.toBeNull();

      // 未勾选时强行触发表单 submit 仍零派发
      host.dispatchEvent(host.findByTestId(root, 'reset-dialog')!, 'submit');
      await flushMicrotasks(4);
      expect(confirmPayloads).toHaveLength(0);

      // 勾选后再切到 Soft 再切回 Hard -> 必须自动复位勾选并重新禁用
      host.dispatchEvent(host.findByTestId(root, 'reset-hard-confirm-checkbox')!, 'change', {
        currentTarget: { checked: true },
        target: { checked: true },
      });
      await flushMicrotasks(4);
      flushSync();
      expect(host.findByTestId(root, 'reset-confirm-btn')!.getAttribute('disabled')).toBeNull();

      host.dispatchEvent(host.findByTestId(root, 'reset-mode-soft')!, 'change');
      await flushMicrotasks(4);
      flushSync();
      host.dispatchEvent(host.findByTestId(root, 'reset-mode-hard')!, 'change');
      await flushMicrotasks(4);
      flushSync();
      expect(host.findByTestId(root, 'reset-confirm-btn')!.getAttribute('disabled')).not.toBeNull();

      // 重新勾选后提交 -> 成功触发 confirmHardReset: true
      host.dispatchEvent(host.findByTestId(root, 'reset-hard-confirm-checkbox')!, 'change', {
        currentTarget: { checked: true },
        target: { checked: true },
      });
      await flushMicrotasks(4);
      flushSync();
      host.dispatchEvent(host.findByTestId(root, 'reset-dialog')!, 'submit');
      await flushMicrotasks(4);

      expect(confirmPayloads).toEqual([
        {
          targetCommitOid: OID_TARGET,
          mode: 'Hard',
          confirmHardReset: true,
        },
      ]);
    } finally {
      await unmount(mounted);
      restoreGlobals();
    }
  });
});

describe('12C.2 进行中 Revert 横幅与 History 写操作编排（含恢复锁原子配对）', () => {
  it('ShellNotices 进行中 Revert 横幅按冲突数控制 Continue 禁用态，RevertAbortConfirmDialog 正常渲染', () => {
    const withConflict = render(ShellNotices, {
      props: {
        showRecovery: false,
        recoveryReason: null,
        showRevertInProgress: true,
        revertConflictCount: 2,
        isWorkingCopyView: false,
        notice: null,
        onRecover: () => {},
        onContinueRevert: () => {},
        onRequestAbortRevert: () => {},
        onOpenWorkingCopy: () => {},
        onDismissNotice: () => {},
      },
    });
    expect(withConflict.body).toContain('revert-in-progress-banner');
    expect(withConflict.body).toContain('2 个冲突文件');
    expect(withConflict.body).toMatch(/data-testid="revert-banner-continue-btn"[^>]*disabled/);
    expect(withConflict.body).toContain('revert-banner-open-wc-btn');

    const cleanReverting = render(ShellNotices, {
      props: {
        showRecovery: false,
        recoveryReason: null,
        showRevertInProgress: true,
        revertConflictCount: 0,
        isWorkingCopyView: true,
        notice: null,
        onRecover: () => {},
        onContinueRevert: () => {},
        onRequestAbortRevert: () => {},
        onDismissNotice: () => {},
      },
    });
    expect(cleanReverting.body).toContain('冲突均已清空');
    expect(cleanReverting.body).not.toMatch(
      /data-testid="revert-banner-continue-btn"[^>]*disabled/,
    );

    const abortDialog = render(RevertAbortConfirmDialog, {
      props: {
        conflictCount: 1,
        onCancel: () => {},
        onConfirm: () => {},
      },
    });
    expect(abortDialog.body).toContain('git revert --abort');
    expect(abortDialog.body).toContain('确认中止 Revert');
  });

  it('historyOps：严格剥离 confirmHardReset、校验合并 mainline、支持 Revert Continue/Abort 及恢复锁原子配对', async () => {
    const snap = makeSnapshot();
    const gen = repoStore.selectRepo(snap.repoId);
    expect(repoStore.applySnapshot(snap, { generation: gen })).toBe(true);

    const repoOpState = createRepoOperationState();
    const notices: ShellNoticeInput[] = [];
    const sentRevertReqs: RevertCommitRequest[] = [];
    const sentResetReqs: Array<Record<string, unknown>> = [];
    const sentContinueReqs: RevertContinueRequest[] = [];
    const sentAbortReqs: RevertAbortRequest[] = [];
    let abortShouldFailUncertain = false;

    const adapter: IpcTransportAdapter = {
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        if (command === IPC_COMMANDS.REPO_REVERT_COMMIT) {
          const req = args?.request as RevertCommitRequest;
          sentRevertReqs.push(req);
          const resp: RevertCommitResponse = {
            operationId: req.operationId,
            snapshot: makeSnapshot({
              stateVersion: 11,
              operationKind: 'Reverting',
              conflictCount: 1,
              conflictedPaths: ['src/login.ts'],
            }),
            hasConflicts: true,
            createdCommitOid: null,
          };
          return resp as T;
        }
        if (command === IPC_COMMANDS.REPO_REVERT_CONTINUE) {
          const req = args?.request as RevertContinueRequest;
          sentContinueReqs.push(req);
          const resp: RevertCommitResponse = {
            operationId: req.operationId,
            snapshot: makeSnapshot({
              stateVersion: 13,
              operationKind: 'None',
              headOid: OID_CREATED,
            }),
            hasConflicts: false,
            createdCommitOid: OID_CREATED,
          };
          return resp as T;
        }
        if (command === IPC_COMMANDS.REPO_REVERT_ABORT) {
          const req = args?.request as RevertAbortRequest;
          sentAbortReqs.push(req);
          if (abortShouldFailUncertain) {
            const err: CommandError = {
              code: 'GitCliFailed',
              message: 'revert abort 未回卷 HEAD',
              retryable: false,
              details: { reason: 'revert_abort_did_not_rewind_head' },
            };
            throw err;
          }
          const resp: RevertCommitResponse = {
            operationId: req.operationId,
            snapshot: makeSnapshot({
              stateVersion: 15,
              operationKind: 'None',
            }),
            hasConflicts: false,
            createdCommitOid: null,
          };
          return resp as T;
        }
        if (command === IPC_COMMANDS.REPO_RESET_COMMIT) {
          const req = args?.request as ResetCommitRequest;
          sentResetReqs.push(args?.request as Record<string, unknown>);
          const resp: ResetCommitResponse = {
            operationId: req.operationId,
            snapshot: makeSnapshot({
              stateVersion: 16,
              headOid: req.targetCommitOid,
            }),
            previousHeadOid: OID_HEAD,
            newHeadOid: req.targetCommitOid,
            mode: req.mode,
          };
          return resp as T;
        }
        throw new Error(`Unexpected command: ${command}`);
      },
    };
    setIpcTransportAdapter(adapter);

    const historyOps = createHistoryOperations({
      activityController: makeStubActivity(),
      repoOperationState: repoOpState,
      invokeCancelBackendOperation: async () => {},
      isSameActiveRepoSession: (id, g) =>
        repoStore.activeRepoId === id && repoStore.selectionGeneration === g,
      rescanRepoSnapshot: async () => makeSnapshot({ stateVersion: 12 }),
      loadRefsForActiveRepo: async () => null,
      syncStoresAfterSnapshotApplied: () => {},
      bumpHistoryRefreshSeq: () => {},
      switchToWorkingCopyView: () => {},
      setNotice: (n) => {
        notices.push(n);
      },
    });

    // 1. 合并提交缺少合法 mainline 直接拦截零 IPC
    await expect(
      historyOps.revertCommit({
        targetCommitOid: OID_TARGET,
        parentCount: 2,
      }),
    ).rejects.toMatchObject({ code: 'InvalidInput' });
    expect(sentRevertReqs).toHaveLength(0);

    // 2. 合并提交带 mainline=2 执行 Revert 并返回冲突态
    const revRes = await historyOps.revertCommit({
      targetCommitOid: OID_TARGET,
      parentCount: 2,
      mainline: 2,
      noCommit: false,
    });
    expect(revRes.hasConflicts).toBe(true);
    expect(sentRevertReqs[0]?.mainline).toBe(2);

    // 3. 仍有冲突时调用 revertContinue 被前端拦截
    await expect(historyOps.revertContinue()).rejects.toMatchObject({
      code: 'RepoConflict',
    });
    expect(sentContinueReqs).toHaveLength(0);

    // 4. 冲突清空后继续 Revert 成功
    repoStore.applySnapshot(
      makeSnapshot({
        stateVersion: 12,
        operationKind: 'Reverting',
        conflictCount: 0,
        conflictedPaths: [],
      }),
      { generation: gen },
    );
    const contRes = await historyOps.revertContinue();
    expect(contRes.response.createdCommitOid).toBe(OID_CREATED);
    expect(sentContinueReqs).toHaveLength(1);

    // 5. 未确认 revertAbort 被阻止
    repoStore.applySnapshot(
      makeSnapshot({
        stateVersion: 14,
        operationKind: 'Reverting',
        conflictCount: 1,
        conflictedPaths: ['a.ts'],
      }),
      { generation: gen },
    );
    await expect(historyOps.revertAbort({ confirmAbort: false })).rejects.toMatchObject({
      code: 'InvalidInput',
    });
    expect(sentAbortReqs).toHaveLength(0);

    // 6. Abort 返回 revert_abort_did_not_rewind_head -> 触发 Wave 2B 恢复锁
    abortShouldFailUncertain = true;
    await expect(historyOps.revertAbort({ confirmAbort: true })).rejects.toMatchObject({
      code: 'GitCliFailed',
    });
    expect(repoOpState.isRepoNeedsRecovery(snap.repoId, gen)).toBe(true);
    const lockSeq = repoOpState.getWorkingCopyRecoveryLockSeq(snap.repoId, gen);

    // 恢复锁期间 Reset 被阻断
    await expect(
      historyOps.resetCommit({
        targetCommitOid: OID_TARGET,
        mode: 'Soft',
      }),
    ).rejects.toMatchObject({ code: 'StaleState' });

    // 合法手动刷新解锁后执行 Hard Reset
    const attemptSeq = repoOpState.beginRepoRefreshAttempt(snap.repoId, gen);
    repoOpState.recordRepoRefreshAccepted(snap.repoId, gen, {
      minLockSeq: lockSeq,
      minRefreshAttemptSeq: attemptSeq,
    });
    expect(repoOpState.isRepoNeedsRecovery(snap.repoId, gen)).toBe(false);

    // 7. Hard Reset 未带 confirmHardReset: true 被前端阻断（零 IPC）
    await expect(
      historyOps.resetCommit({
        targetCommitOid: OID_TARGET,
        mode: 'Hard',
        confirmHardReset: false,
      }),
    ).rejects.toMatchObject({ code: 'InvalidInput' });
    expect(sentResetReqs).toHaveLength(0);

    // 8. Hard Reset 带 confirmHardReset: true 执行成功，且发往后端的载荷绝不包含 confirmHardReset
    const resetRes = await historyOps.resetCommit({
      targetCommitOid: OID_TARGET,
      mode: 'Hard',
      confirmHardReset: true,
    });
    expect(resetRes.response.newHeadOid).toBe(OID_TARGET);
    expect(sentResetReqs).toHaveLength(1);
    expect('confirmHardReset' in sentResetReqs[0]).toBe(false);
    expect(Object.keys(sentResetReqs[0]).sort()).toEqual([
      'expectedHeadOid',
      'expectedIndexVersion',
      'expectedStateVersion',
      'mode',
      'operationId',
      'repoId',
      'targetCommitOid',
    ]);
    expect(notices.length).toBeGreaterThan(0);
  });
});

describe('12C.2 Round 2 回归：P0-01 Hard Reset 基线冻结、P1-09 恢复锁弹窗禁用、P1-10 Abort 模态隔离、P1-11 准确数据损失文案', () => {
  it('W3B-R1-P0-01：Hard Reset 冻结基线与当前快照失配时（同仓切分支/升版/换 HEAD）直接拒绝零 IPC，匹配时仍严格仅发 7 字段', async () => {
    const snap = makeSnapshot({
      headBranch: 'feature/a',
      headOid: OID_HEAD,
      stateVersion: 20,
      indexVersion: 5,
    });
    const gen = repoStore.selectRepo(snap.repoId);
    expect(repoStore.applySnapshot(snap, { generation: gen })).toBe(true);

    const repoOpState = createRepoOperationState();
    const sentRawResetReqs: Array<Record<string, unknown>> = [];

    setIpcTransportAdapter({
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        if (command === IPC_COMMANDS.REPO_RESET_COMMIT) {
          const raw = args?.request as Record<string, unknown>;
          const req = args?.request as ResetCommitRequest;
          sentRawResetReqs.push(raw);
          const resp: ResetCommitResponse = {
            operationId: req.operationId,
            snapshot: makeSnapshot({
              stateVersion: 22,
              indexVersion: 6,
              headBranch: 'feature/b',
              headOid: req.targetCommitOid,
            }),
            previousHeadOid: req.expectedHeadOid,
            newHeadOid: req.targetCommitOid,
            mode: req.mode,
          };
          return resp as T;
        }
        throw new Error(`Unexpected command: ${command}`);
      },
    });

    const historyOps = createHistoryOperations({
      activityController: makeStubActivity(),
      repoOperationState: repoOpState,
      invokeCancelBackendOperation: async () => {},
      isSameActiveRepoSession: (id, g) =>
        repoStore.activeRepoId === id && repoStore.selectionGeneration === g,
      rescanRepoSnapshot: async () => snap,
      loadRefsForActiveRepo: async () => null,
      syncStoresAfterSnapshotApplied: () => {},
      bumpHistoryRefreshSeq: () => {},
      switchToWorkingCopyView: () => {},
      setNotice: () => {},
    });

    // 冻结分支 A 的基线后，外部将同仓切换至分支 B 并推进双版本
    const frozenBaselineBranchA = {
      repoId: snap.repoId,
      selectionGeneration: gen,
      headKind: snap.headKind,
      headBranch: 'feature/a',
      headOid: OID_HEAD,
      stateVersion: 20,
      indexVersion: 5,
      targetCommitOid: OID_TARGET,
      mode: 'Hard' as const,
    };

    const driftedSnap = makeSnapshot({
      headBranch: 'feature/b',
      headOid: OID_CREATED,
      stateVersion: 21,
      indexVersion: 6,
    });
    expect(repoStore.applySnapshot(driftedSnap, { generation: gen })).toBe(true);

    // 1. 携带过期基线提交 -> 必须在前端拦截零 IPC
    await expect(
      historyOps.resetCommit({
        repoId: snap.repoId,
        targetCommitOid: OID_TARGET,
        mode: 'Hard',
        confirmHardReset: true,
        confirmedHardResetBaseline: frozenBaselineBranchA,
      }),
    ).rejects.toMatchObject({ code: 'StaleState' });
    expect(sentRawResetReqs).toHaveLength(0);

    // 2. 携带空基线（null）提交 -> 同样拦截零 IPC
    await expect(
      historyOps.resetCommit({
        repoId: snap.repoId,
        targetCommitOid: OID_TARGET,
        mode: 'Hard',
        confirmHardReset: true,
        confirmedHardResetBaseline: null,
      }),
    ).rejects.toMatchObject({ code: 'StaleState' });
    expect(sentRawResetReqs).toHaveLength(0);

    // 3. 重新确认最新基线 -> 放行并严格仅发送后端 7 字段白名单
    await historyOps.resetCommit({
      repoId: snap.repoId,
      targetCommitOid: OID_TARGET,
      mode: 'Hard',
      confirmHardReset: true,
      confirmedHardResetBaseline: {
        repoId: driftedSnap.repoId,
        selectionGeneration: gen,
        headKind: driftedSnap.headKind,
        headBranch: 'feature/b',
        headOid: OID_CREATED,
        stateVersion: 21,
        indexVersion: 6,
        targetCommitOid: OID_TARGET,
        mode: 'Hard',
      },
    });
    expect(sentRawResetReqs).toHaveLength(1);
    expect(Object.keys(sentRawResetReqs[0]).sort()).toEqual([
      'expectedHeadOid',
      'expectedIndexVersion',
      'expectedStateVersion',
      'mode',
      'operationId',
      'repoId',
      'targetCommitOid',
    ]);
  });

  it('W3B-R1-P1-09：ResetDialog / RevertDialog / RevertAbortConfirmDialog 消费恢复锁并阻断提交', async () => {
    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const ClientResetDialog = await compileClientSvelteComponent(
      'src/components/commit-list/ResetDialog.svelte',
      host.renderer,
    );
    const ClientRevertDialog = await compileClientSvelteComponent(
      'src/components/commit-list/RevertDialog.svelte',
      host.renderer,
    );
    const ClientAbortDialog = await compileClientSvelteComponent(
      'src/components/commit-list/RevertAbortConfirmDialog.svelte',
      host.renderer,
    );

    let confirmCalls = 0;
    const root1 = host.createHostRoot();
    const m1 = mount(ClientResetDialog, {
      target: root1,
      renderer: host.renderer,
      props: {
        entry: makeCommitEntry(),
        snapshot: makeSnapshot(),
        selectionGeneration: 1,
        needsRecovery: true,
        recoveryReason: 'Reset 写后状态不确定',
        onCancel: () => {},
        onConfirm: () => {
          confirmCalls += 1;
        },
      },
    });
    const root2 = host.createHostRoot();
    const m2 = mount(ClientRevertDialog, {
      target: root2,
      renderer: host.renderer,
      props: {
        entry: makeCommitEntry(),
        needsRecovery: true,
        recoveryReason: 'Revert 写后状态不确定',
        onCancel: () => {},
        onConfirm: () => {
          confirmCalls += 1;
        },
      },
    });
    const root3 = host.createHostRoot();
    const m3 = mount(ClientAbortDialog, {
      target: root3,
      renderer: host.renderer,
      props: {
        conflictCount: 1,
        stagedCount: 2,
        dirtyCount: 3,
        needsRecovery: true,
        recoveryReason: 'Abort 写后状态不确定',
        onCancel: () => {},
        onConfirm: () => {
          confirmCalls += 1;
        },
      },
    });

    try {
      await flushMicrotasks(4);
      flushSync();

      expect(host.findByTestId(root1, 'reset-recovery-blocked')).not.toBeNull();
      expect(host.findByTestId(root1, 'reset-confirm-btn')!.getAttribute('disabled')).not.toBeNull();
      host.dispatchEvent(host.findByTestId(root1, 'reset-dialog')!, 'submit');

      expect(host.findByTestId(root2, 'revert-recovery-blocked')).not.toBeNull();
      expect(host.findByTestId(root2, 'revert-confirm-btn')!.getAttribute('disabled')).not.toBeNull();
      host.dispatchEvent(host.findByTestId(root2, 'revert-dialog')!, 'submit');

      expect(host.findByTestId(root3, 'revert-abort-recovery-blocked')).not.toBeNull();
      expect(host.findByTestId(root3, 'revert-abort-confirm-btn')!.getAttribute('disabled')).not.toBeNull();
      host.dispatchEvent(host.findByTestId(root3, 'revert-abort-confirm-btn')!, 'click');

      await flushMicrotasks(4);
      expect(confirmCalls).toBe(0);
    } finally {
      await unmount(m1);
      await unmount(m2);
      await unmount(m3);
      restoreGlobals();
    }
  });

  it('W3B-R1-P1-10：Abort 确认模态打开期间禁用背景 Continue/Abort 并施加 inert，且编排层 revertContinue 直接阻断零 IPC', async () => {
    const renderedModalOpen = render(ShellNotices, {
      props: {
        showRecovery: false,
        recoveryReason: null,
        showRevertInProgress: true,
        revertConflictCount: 0,
        modalOpen: true,
        isWorkingCopyView: true,
        notice: null,
        onRecover: () => {},
        onContinueRevert: () => {},
        onRequestAbortRevert: () => {},
        onDismissNotice: () => {},
      },
    });
    expect(renderedModalOpen.body).toMatch(
      /data-testid="revert-banner-continue-btn"[^>]*disabled/,
    );
    expect(renderedModalOpen.body).toMatch(
      /data-testid="revert-banner-abort-btn"[^>]*disabled/,
    );
    expect(renderedModalOpen.body).toContain('inert');

    const snap = makeSnapshot({
      operationKind: 'Reverting',
      conflictCount: 0,
      conflictedPaths: [],
    });
    const gen = repoStore.selectRepo(snap.repoId);
    repoStore.applySnapshot(snap, { generation: gen });

    let continueIpcCount = 0;
    setIpcTransportAdapter({
      async invoke<T>(command: string): Promise<T> {
        if (command === IPC_COMMANDS.REPO_REVERT_CONTINUE) {
          continueIpcCount += 1;
        }
        throw new Error(`Should not invoke ${command}`);
      },
    });

    const historyOps = createHistoryOperations({
      activityController: makeStubActivity(),
      repoOperationState: createRepoOperationState(),
      invokeCancelBackendOperation: async () => {},
      isSameActiveRepoSession: (id, g) =>
        repoStore.activeRepoId === id && repoStore.selectionGeneration === g,
      rescanRepoSnapshot: async () => snap,
      loadRefsForActiveRepo: async () => null,
      syncStoresAfterSnapshotApplied: () => {},
      bumpHistoryRefreshSeq: () => {},
      switchToWorkingCopyView: () => {},
      setNotice: () => {},
      isRevertAbortModalOpen: () => true,
      isBlockingModalOpen: () => true,
    });

    await expect(historyOps.revertContinue()).rejects.toMatchObject({
      code: 'InvalidInput',
    });
    expect(continueIpcCount).toBe(0);
  });

  it('W3B-R1-P1-11：Revert Abort 明确提示影响整个暂存区与额外暂存文件并显示实际数量，Mixed Reset 不承诺“不丢代码”并明示暂存区独有版本风险', async () => {
    const abortRendered = render(RevertAbortConfirmDialog, {
      props: {
        conflictCount: 1,
        stagedCount: 3,
        dirtyCount: 5,
        onCancel: () => {},
        onConfirm: () => {},
      },
    });
    expect(abortRendered.body).toContain('整个暂存区');
    expect(abortRendered.body).toContain('额外修改并暂存');
    expect(abortRendered.body).toContain('1 个未解决冲突文件');
    expect(abortRendered.body).toContain('3 个额外已暂存变更文件');
    expect(abortRendered.body).toContain('合计 5 项变更');

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const ClientResetDialog = await compileClientSvelteComponent(
      'src/components/commit-list/ResetDialog.svelte',
      host.renderer,
    );
    const root = host.createHostRoot();
    const mounted = mount(ClientResetDialog, {
      target: root,
      renderer: host.renderer,
      props: {
        entry: makeCommitEntry(),
        onCancel: () => {},
        onConfirm: () => {},
      },
    });
    try {
      await flushMicrotasks(4);
      flushSync();
      const mixedCard = host.findByTestId(root, 'reset-mode-card-mixed')!;
      const mixedText = host.getTextContent(mixedCard);
      expect(mixedText).not.toContain('不丢代码');
      expect(mixedText).toContain('仅存在于暂存区');
      expect(mixedText).toContain('中间版本会丢失');
    } finally {
      await unmount(mounted);
      restoreGlobals();
    }
  });
});

describe('12C.2 Round 3 最终收口回归：R2-P1-03 Revert Abort 流程冻结、P1-08 旧会话 Revert 冲突零污染', () => {
  it('W3B-R2-P1-03：Abort 确认冻结 v70/index v3 基线后，经 None v71 又新起另一 Revert v72/index v5 时，弹窗失效且编排层拦截零 IPC', async () => {
    const snapV70 = makeSnapshot({
      stateVersion: 70,
      indexVersion: 3,
      headBranch: 'main',
      headOid: OID_HEAD,
      operationKind: 'Reverting',
      conflictCount: 0,
      conflictedPaths: [],
      files: [
        {
          repoPath: 'src/old-revert-a.ts',
          displayPath: 'src/old-revert-a.ts',
          indexStatus: 'Modified',
          worktreeStatus: 'Unmodified',
          isConflicted: false,
          oldPath: null,
        },
      ],
    });
    const gen = repoStore.selectRepo(snapV70.repoId);
    expect(repoStore.applySnapshot(snapV70, { generation: gen })).toBe(true);

    const frozenBaselineV70 = captureRevertAbortBaseline(snapV70, gen);
    expect(frozenBaselineV70).not.toBeNull();

    // 推进到 None v71，再切换另一分支新起另一 Revert v72 / index v5
    const snapNoneV71 = makeSnapshot({
      stateVersion: 71,
      indexVersion: 4,
      headBranch: 'main',
      headOid: OID_CREATED,
      operationKind: 'None',
    });
    expect(repoStore.applySnapshot(snapNoneV71, { generation: gen })).toBe(true);
    expect(captureRevertAbortBaseline(snapNoneV71, gen)).toBeNull();

    const snapNewRevertV72 = makeSnapshot({
      stateVersion: 72,
      indexVersion: 5,
      headBranch: 'feature/new-revert',
      headOid: OID_TARGET,
      operationKind: 'Reverting',
      conflictCount: 0,
      conflictedPaths: [],
      files: [
        {
          repoPath: 'src/new-revert-b.ts',
          displayPath: 'src/new-revert-b.ts',
          indexStatus: 'Added',
          worktreeStatus: 'Unmodified',
          isConflicted: false,
          oldPath: null,
        },
      ],
    });
    expect(repoStore.applySnapshot(snapNewRevertV72, { generation: gen })).toBe(true);

    const sentAbortReqs: RevertAbortRequest[] = [];
    setIpcTransportAdapter({
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        if (command === IPC_COMMANDS.REPO_REVERT_ABORT) {
          sentAbortReqs.push(args?.request as RevertAbortRequest);
          const resp: RevertCommitResponse = {
            operationId: (args?.request as RevertAbortRequest).operationId,
            snapshot: makeSnapshot({
              stateVersion: 73,
              indexVersion: 6,
              operationKind: 'None',
            }),
            hasConflicts: false,
            createdCommitOid: null,
            diagnosticOutput: null,
          };
          return resp as T;
        }
        throw new Error(`Unexpected command: ${command}`);
      },
    });

    const historyOps = createHistoryOperations({
      activityController: makeStubActivity(),
      repoOperationState: createRepoOperationState(),
      invokeCancelBackendOperation: async () => {},
      isSameActiveRepoSession: (id, g) =>
        repoStore.activeRepoId === id && repoStore.selectionGeneration === g,
      rescanRepoSnapshot: async () => snapNewRevertV72,
      loadRefsForActiveRepo: async () => null,
      syncStoresAfterSnapshotApplied: () => {},
      bumpHistoryRefreshSeq: () => {},
      switchToWorkingCopyView: () => {},
      setNotice: () => {},
    });

    // 1. 携带旧冻结基线 v70 调用 revertAbort -> 必须抛出 StaleState 且零 IPC
    await expect(
      historyOps.revertAbort({
        repoId: snapV70.repoId,
        confirmAbort: true,
        confirmedAbortBaseline: frozenBaselineV70,
      }),
    ).rejects.toMatchObject({
      code: 'StaleState',
      details: { reason: 'revert_abort_confirmation_baseline_mismatch' },
    });
    expect(sentAbortReqs).toHaveLength(0);

    // 2. RevertAbortConfirmDialog 绑定旧基线 v70 与新快照 v72 -> 展示漂移告警、禁用确认并拦截点击
    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const ClientAbortDialog = await compileClientSvelteComponent(
      'src/components/commit-list/RevertAbortConfirmDialog.svelte',
      host.renderer,
    );
    const root = host.createHostRoot();
    let confirmClicks = 0;
    const mounted = mount(ClientAbortDialog, {
      target: root,
      renderer: host.renderer,
      props: {
        conflictCount: 0,
        stagedCount: 1,
        dirtyCount: 1,
        baseline: frozenBaselineV70,
        snapshot: snapNewRevertV72,
        selectionGeneration: gen,
        onCancel: () => {},
        onConfirm: () => {
          confirmClicks += 1;
        },
      },
    });
    try {
      await flushMicrotasks(4);
      flushSync();
      expect(host.findByTestId(root, 'revert-abort-baseline-drifted')).not.toBeNull();
      const btn = host.findByTestId(root, 'revert-abort-confirm-btn')!;
      expect(btn.getAttribute('disabled')).not.toBeNull();
      host.dispatchEvent(btn, 'click');
      await flushMicrotasks(4);
      expect(confirmClicks).toBe(0);
    } finally {
      await unmount(mounted);
      restoreGlobals();
    }

    // 3. 重新捕获新流程 v72 基线后确认 -> 正常放行且严格仅发送后端 4 字段白名单
    const freshBaselineV72 = captureRevertAbortBaseline(snapNewRevertV72, gen);
    await historyOps.revertAbort({
      repoId: snapNewRevertV72.repoId,
      confirmAbort: true,
      confirmedAbortBaseline: freshBaselineV72,
    });
    expect(sentAbortReqs).toHaveLength(1);
    expect(sentAbortReqs[0]).toMatchObject({
      repoId: snapNewRevertV72.repoId,
      expectedStateVersion: 72,
      expectedIndexVersion: 5,
    });
    expect(Object.keys(sentAbortReqs[0]).sort()).toEqual([
      'expectedIndexVersion',
      'expectedStateVersion',
      'operationId',
      'repoId',
    ]);
  });

  it('W3B-R1-P1-08：同仓 v50 发起 Revert 挂起、关仓重开接纳干净 v51 后，旧 Revert 迟到返回冲突 v52 绝不污染 Activity 活跃冲突计数', async () => {
    const repoId = 'repo-reopen-revert-conflict';
    const snapV50 = makeSnapshot({ repoId, stateVersion: 50, conflictCount: 0 });
    const gen1 = repoStore.selectRepo(repoId);
    expect(repoStore.applySnapshot(snapV50, { generation: gen1 })).toBe(true);

    const activity = makeStubActivity();
    activity.setActiveRepo?.(repoId, gen1);
    activity.syncRepoSnapshot?.(snapV50, {
      setActive: true,
      selectionGeneration: gen1,
    });

    let resolveRevert!: (resp: RevertCommitResponse) => void;
    const revertBarrier = new Promise<RevertCommitResponse>((res) => {
      resolveRevert = res;
    });

    setIpcTransportAdapter({
      async invoke<T>(command: string): Promise<T> {
        if (command === IPC_COMMANDS.REPO_REVERT_COMMIT) {
          return (await revertBarrier) as T;
        }
        throw new Error(`Unexpected command: ${command}`);
      },
    });

    const historyOps = createHistoryOperations({
      activityController: activity,
      repoOperationState: createRepoOperationState(),
      invokeCancelBackendOperation: async () => {},
      isSameActiveRepoSession: (id, g) =>
        repoStore.activeRepoId === id && repoStore.selectionGeneration === g,
      rescanRepoSnapshot: async () => snapV50,
      loadRefsForActiveRepo: async () => null,
      syncStoresAfterSnapshotApplied: () => {},
      bumpHistoryRefreshSeq: () => {},
      switchToWorkingCopyView: () => {},
      setNotice: () => {},
    });

    const oldRevertPromise = historyOps.revertCommit({
      repoId,
      targetCommitOid: OID_TARGET,
    });
    await flushMicrotasks(4);

    // 关仓重开同仓并接纳干净 v51
    repoStore.selectRepo(null);
    const gen2 = repoStore.selectRepo(repoId);
    const cleanV51 = makeSnapshot({ repoId, stateVersion: 51, conflictCount: 0 });
    expect(repoStore.applySnapshot(cleanV51, { generation: gen2 })).toBe(true);
    activity.setActiveRepo?.(repoId, gen2);
    activity.syncRepoSnapshot?.(cleanV51, {
      setActive: true,
      selectionGeneration: gen2,
    });

    // 旧 Revert 迟到返回带冲突 v52 -> 绝不污染当前会话
    resolveRevert({
      operationId: 'op-stale-revert-v52',
      snapshot: makeSnapshot({
        repoId,
        stateVersion: 52,
        operationKind: 'Reverting',
        conflictCount: 1,
        conflictedPaths: ['src/app.ts'],
      }),
      hasConflicts: true,
      createdCommitOid: null,
      diagnosticOutput: null,
    });
    await oldRevertPromise;

    expect(repoStore.stateVersion).toBe(51);
    expect(activity.getState().summary.conflictCount).toBe(0);
    expect(activity.getState().summary.hasConflict).toBe(false);
    expect(activity.getState().repoConflictTracking?.get(repoId)?.snapshotStateVersion).toBe(51);
  });
});
