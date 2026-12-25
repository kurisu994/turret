// UI-6（分支与冲突恢复）单元测试与静态红线 / 深浅主题 Token 对称性验收：
// 1. 全分支操作结构化确认摘要（Create / Checkout / Rename / Delete / Merge / Rebase），含 Rebase 方向、HEAD vs 浏览区分、分离头、远端跟踪与 Unborn；
// 2. 操作结果反馈分类：拒绝 / 错误 / 取消绝不冒充成功 + 下一步指引，Merge 四态、Rebase 三态与 Continue/Skip/Abort 多步剩余冲突真实反馈；
// 3. 冲突恢复视图模型（5 类冲突状态、未解决冲突严格禁 Continue、Merge 绝不提供 Skip、Rebase/Cherry-pick/Revert 允许 Skip、冲突清零就绪引导）；
// 4. UI-6 全部源码静态质量红线、零硬编码 hex/px 及 src/app.css 三段主题与 900px 窄窗 `--branch-*` Token 1:1 对称性（零孤儿 Token）。

import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { afterEach, describe, expect, it } from 'vitest';
import {
  IPC_COMMANDS,
  setIpcTransportAdapter,
  type AllowedActions,
  type CommandError,
  type FileStatusEntry,
  type IpcTransportAdapter,
  type RepoSnapshot,
} from '$lib/ipc';
import type {
  RefEntry,
  RefTreeSnapshot,
} from '$lib/ipc_m11';
import { repoStore } from '$stores/repo.svelte';
import {
  buildBranchCreateSummary,
  buildBranchOpSummary,
  buildCheckoutDialogOptions,
  classifyCheckoutTargetRef,
  formatHeadIdentityLabel,
  type BranchOpDialogState,
} from '../../src/app/branch-dialog-model';
import {
  buildBranchCancelledNotice,
  classifyBranchCommandError,
  classifyMergeOutcome,
  classifyOperationExitOutcome,
  classifyRebaseOutcome,
  inferShellNoticeFromText,
  resolveLatestRefTargetOid,
  resolveShellNoticeViewModel,
  type ShellNoticePayload,
} from '../../src/app/branch-operation-feedback';
import { createBranchDialogController } from '../../src/app/branch-dialog-controller';
import { createBranchDeleteOperations } from '../../src/app/branch-delete-operations';
import { createBranchMergeOperations } from '../../src/app/branch-merge-operations';
import type { BranchOperationDeps } from '../../src/app/branch-operation-support';
import { createBranchWriteOperations } from '../../src/app/branch-write-operations';
import { createRepoOperationState } from '../../src/app/repo-operation-state.svelte';
import { createRepoWriteOperations } from '../../src/app/repo-write-operations';
import { createActivityController } from '../../src/components/toolbar/Activity.controller';
import { resolveEffectiveStartPointKind } from '../../src/components/toolbar/branchCreateDialogModel';
import {
  CUSTOM_START_POINT_SENTINEL,
  type BranchCurrentSummary,
  type BranchDropdownItem,
} from '../../src/components/toolbar/Branch.types';
import {
  buildConflictRecoveryGuide,
  buildStatusBannerModel,
  getAllowedOperationButtons,
} from '../../src/components/working-copy/statusBannerModel';

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const REPO_ROOT = path.resolve(__dirname, '../..');

function makeOid(seed: number): string {
  return seed.toString(16).padStart(40, '0');
}

function makeAllowed(overrides: Partial<AllowedActions> = {}): AllowedActions {
  return {
    hasStagedChanges: false,
    canCommit: false,
    canStage: true,
    canUnstage: false,
    canContinueOperation: false,
    canSkipOperation: false,
    canAbortOperation: false,
    canCreateBranchAtHead: true,
    ...overrides,
  };
}

function makeSnapshot(overrides: Partial<RepoSnapshot> = {}): RepoSnapshot {
  return {
    repoId: overrides.repoId ?? 'repo-ui6-unit',
    worktreePath: '/tmp/turret-ui6-unit',
    gitDirPath: '/tmp/turret-ui6-unit/.git',
    stateVersion: overrides.stateVersion ?? 4,
    indexVersion: overrides.indexVersion ?? 2,
    headKind: overrides.headKind ?? 'Normal',
    headBranch: overrides.headBranch === undefined ? 'main' : overrides.headBranch,
    headOid: overrides.headOid === undefined ? makeOid(101) : overrides.headOid,
    operationKind: overrides.operationKind ?? 'None',
    operationStep: overrides.operationStep ?? null,
    operationTotal: overrides.operationTotal ?? null,
    conflictCount: overrides.conflictCount ?? 0,
    conflictedPaths: overrides.conflictedPaths ?? [],
    files: overrides.files ?? [],
    allowedActions: makeAllowed(overrides.allowedActions),
  };
}

function makeRefEntry(overrides: Partial<RefEntry> = {}): RefEntry {
  return {
    fullName: 'refs/heads/feature/login',
    shortName: 'feature/login',
    kind: 'LocalBranch',
    targetOid: makeOid(202),
    isHead: false,
    upstreamFullName: null,
    aheadBehind: null,
    remoteName: null,
    ...overrides,
  };
}

function makeRefsSnapshot(repoId = 'repo-ui6-unit'): RefTreeSnapshot {
  return {
    repoId,
    stateVersion: 4,
    headRef: 'refs/heads/main',
    headOid: makeOid(101),
    dirty: false,
    lastFetchTimestampMs: null,
    localBranches: [
      makeRefEntry({
        fullName: 'refs/heads/main',
        shortName: 'main',
        targetOid: makeOid(101),
        isHead: true,
      }),
      makeRefEntry({
        fullName: 'refs/heads/feature/login',
        shortName: 'feature/login',
        targetOid: makeOid(202),
      }),
    ],
    remoteBranches: [
      makeRefEntry({
        fullName: 'refs/remotes/origin/feature/login',
        shortName: 'origin/feature/login',
        kind: 'RemoteBranch',
        targetOid: makeOid(203),
        remoteName: 'origin',
      }),
    ],
    tags: [
      makeRefEntry({
        fullName: 'refs/tags/v1.0.0',
        shortName: 'v1.0.0',
        kind: 'Tag',
        targetOid: makeOid(204),
      }),
    ],
  };
}

function makeCurrentSummary(
  overrides: Partial<BranchCurrentSummary> = {},
): BranchCurrentSummary {
  return {
    hasRepo: true,
    headKind: 'Normal',
    branchName: 'main',
    displayLabel: 'main',
    dirty: false,
    ahead: 0,
    behind: 0,
    diverged: false,
    ...overrides,
  };
}

function makeDropdownBranches(): BranchDropdownItem[] {
  return [
    {
      shortName: 'main',
      fullName: 'refs/heads/main',
      targetOid: makeOid(101),
      isHead: true,
      upstreamFullName: 'refs/remotes/origin/main',
      ahead: 0,
      behind: 0,
      diverged: false,
      hasAheadBehind: true,
      dirty: false,
    },
    {
      shortName: 'feature/login',
      fullName: 'refs/heads/feature/login',
      targetOid: makeOid(202),
      isHead: false,
      upstreamFullName: null,
      ahead: 0,
      behind: 0,
      diverged: false,
      hasAheadBehind: false,
      dirty: false,
    },
  ];
}

afterEach(() => {
  setIpcTransportAdapter(null);
  repoStore.reset();
});

describe('UI-6 · 分支全操作结构化确认摘要（来源 / 目标 / 策略 / 风险）', () => {
  it('Rebase：明确展示将当前 HEAD 重放到目标分支上，支持分离头并严格区分侧栏正在浏览分支', () => {
    const rebaseDialog: BranchOpDialogState = {
      kind: 'rebase',
      repoId: 'repo-1',
      generation: 1,
      entry: makeRefEntry({ shortName: 'feature/login', fullName: 'refs/heads/feature/login' }),
      submitting: false,
      error: null,
    };

    const normalSummary = buildBranchOpSummary({
      dialog: rebaseDialog,
      checkoutOptions: [],
      headBranch: 'main',
      headKind: 'Normal',
      headOid: makeOid(101),
      browsingRefName: 'refs/heads/feature/browsing-only',
    });

    expect(normalSummary.kind).toBe('rebase');
    expect(normalSummary.headline).toContain('当前分支（main）');
    expect(normalSummary.headline).toContain('重放到 feature/login 上');
    expect(normalSummary.sourceValue).toBe('main');
    expect(normalSummary.targetValue).toBe('feature/login');
    expect(normalSummary.riskLevel).toBe('high');
    expect(normalSummary.riskSummary).toContain('不');
    expect(normalSummary.riskSummary).toContain('强推');
    expect(normalSummary.headIdentityNote).toContain('main');
    expect(normalSummary.headIdentityNote).toContain('feature/browsing-only');

    // 分离头 HEAD：明确显示 detached @ <shortOid>
    const detachedOid = 'deadbeef1234567890abcdef1234567890abcdef';
    const detachedSummary = buildBranchOpSummary({
      dialog: rebaseDialog,
      checkoutOptions: [],
      headBranch: null,
      headKind: 'Detached',
      headOid: detachedOid,
      browsingRefName: 'refs/heads/main',
    });
    expect(detachedSummary.sourceValue).toBe('detached @ deadbee');
    expect(detachedSummary.headline).toContain('detached @ deadbee');
    expect(detachedSummary.headIdentityNote).toContain('detached @ deadbee');
    expect(detachedSummary.headIdentityNote).toContain('main');
    expect(
      formatHeadIdentityLabel({ headBranch: null, headKind: 'Detached', headOid: detachedOid }).code,
    ).toBe('detached @ deadbee');
  });

  it('Merge：准确呈现来源 → 当前 HEAD、默认允许快进/仅快进(--ff-only) 与 --no-ff 策略及冲突中止说明', () => {
    const mergeDialogDefault: BranchOpDialogState = {
      kind: 'merge',
      repoId: 'repo-1',
      generation: 1,
      entry: makeRefEntry({ shortName: 'feature/login', fullName: 'refs/heads/feature/login' }),
      noFastForward: false,
      submitting: false,
      error: null,
    };

    const defaultSummary = buildBranchOpSummary({
      dialog: mergeDialogDefault,
      checkoutOptions: [],
      headBranch: 'main',
      headKind: 'Normal',
      headOid: makeOid(101),
      browsingRefName: 'refs/heads/feature/login',
    });
    expect(defaultSummary.headline).toBe('将 feature/login 合入当前分支 main');
    expect(defaultSummary.sourceValue).toBe('feature/login');
    expect(defaultSummary.targetValue).toBe('main');
    expect(defaultSummary.strategyValue).toContain('允许快进');
    expect(defaultSummary.strategyValue).toContain('--ff-only');
    expect(defaultSummary.riskLevel).toBe('medium');
    expect(defaultSummary.riskSummary).toContain('Merge 不提供 Skip');
    expect(defaultSummary.headIdentityNote).toContain('main');
    expect(defaultSummary.headIdentityNote).toContain('feature/login');

    const noffSummary = buildBranchOpSummary({
      dialog: { ...mergeDialogDefault, noFastForward: true },
      checkoutOptions: [],
      headBranch: 'main',
      headKind: 'Normal',
      headOid: makeOid(101),
    });
    expect(noffSummary.strategyValue).toContain('--no-ff');
    expect(noffSummary.strategyDetail).toContain('双父合并提交');
  });

  it('Delete：清晰区分普通安全删除(-d)与强制删除(-D)风险及目标 OID 漂移重确认', () => {
    const baseDelete: Extract<BranchOpDialogState, { kind: 'delete' }> = {
      kind: 'delete',
      repoId: 'repo-1',
      generation: 1,
      entry: makeRefEntry({ shortName: 'feat/cleanup', fullName: 'refs/heads/feat/cleanup' }),
      fullRefName: 'refs/heads/feat/cleanup',
      expectedOid: makeOid(303),
      requiresReconfirmation: false,
      force: false,
      submitting: false,
      error: null,
    };

    const safeSummary = buildBranchOpSummary({
      dialog: baseDelete,
      checkoutOptions: [],
      headBranch: 'main',
      headKind: 'Normal',
      headOid: makeOid(101),
    });
    expect(safeSummary.riskLevel).toBe('low');
    expect(safeSummary.strategyValue).toContain('-d');
    expect(safeSummary.riskSummary).toContain('普通删除');
    expect(safeSummary.targetDetail).toContain('不会删除远端');

    const forceSummary = buildBranchOpSummary({
      dialog: { ...baseDelete, force: true },
      checkoutOptions: [],
      headBranch: 'main',
      headKind: 'Normal',
      headOid: makeOid(101),
    });
    expect(forceSummary.riskLevel).toBe('high');
    expect(forceSummary.strategyValue).toContain('-D');
    expect(forceSummary.riskTitle).toContain('未合并提交');
    expect(forceSummary.riskSummary).toContain('失去');

    const reconfirmSummary = buildBranchOpSummary({
      dialog: { ...baseDelete, requiresReconfirmation: true },
      checkoutOptions: [],
      headBranch: 'main',
      headKind: 'Normal',
      headOid: makeOid(101),
    });
    expect(reconfirmSummary.riskLevel).toBe('high');
    expect(reconfirmSummary.riskBadge).toContain('重新确认');
  });

  it('Rename 与 Checkout：覆盖当前 HEAD 重命名同步、远端/标签分离头提示、跟踪建议与已是当前 HEAD 提醒', () => {
    const renameHead = buildBranchOpSummary({
      dialog: {
        kind: 'rename',
        repoId: 'repo-1',
        generation: 1,
        entry: makeRefEntry({ shortName: 'main', fullName: 'refs/heads/main', isHead: true }),
        newName: 'main-v2',
        touched: true,
        submitting: false,
        error: null,
      },
      checkoutOptions: [],
      headBranch: 'main',
      headKind: 'Normal',
      headOid: makeOid(101),
    });
    expect(renameHead.sourceValue).toBe('main');
    expect(renameHead.targetValue).toBe('main-v2');
    expect(renameHead.strategyDetail).toContain('同步更新 HEAD');
    expect(renameHead.strategyDetail).toContain('不改动工作区');

    const checkoutOptions = buildCheckoutDialogOptions(makeRefsSnapshot());
    expect(
      classifyCheckoutTargetRef({
        targetRef: 'refs/remotes/origin/feature/login',
        checkoutOptions,
        headBranch: 'main',
        headKind: 'Normal',
        headOid: makeOid(101),
      }).category,
    ).toBe('remote');

    const remoteCheckout = buildBranchOpSummary({
      dialog: {
        kind: 'checkout',
        repoId: 'repo-1',
        generation: 1,
        targetRef: 'refs/remotes/origin/feature/login',
        submitting: false,
        error: null,
      },
      checkoutOptions,
      headBranch: 'main',
      headKind: 'Normal',
      headOid: makeOid(101),
    });
    expect(remoteCheckout.riskLevel).toBe('medium');
    expect(remoteCheckout.strategyDetail).toContain('创建本地跟踪分支');
    expect(remoteCheckout.riskSummary).toContain('分离头');

    const tagCheckout = buildBranchOpSummary({
      dialog: {
        kind: 'checkout',
        repoId: 'repo-1',
        generation: 1,
        targetRef: 'refs/tags/v1.0.0',
        submitting: false,
        error: null,
      },
      checkoutOptions,
      headBranch: 'main',
      headKind: 'Normal',
      headOid: makeOid(101),
    });
    expect(tagCheckout.riskLevel).toBe('medium');
    expect(tagCheckout.riskTitle).toContain('分离头');

    const alreadyHeadCheckout = buildBranchOpSummary({
      dialog: {
        kind: 'checkout',
        repoId: 'repo-1',
        generation: 1,
        targetRef: 'refs/heads/main',
        submitting: false,
        error: null,
      },
      checkoutOptions,
      headBranch: 'main',
      headKind: 'Normal',
      headOid: makeOid(101),
    });
    expect(alreadyHeadCheckout.riskBadge).toContain('已是当前 HEAD');
    expect(alreadyHeadCheckout.headline).toContain('已是当前 HEAD');
  });

  it('Create Branch：覆盖本地分支、远端跟踪、分离头提交（含取消检出提醒）与 Unborn 空仓', () => {
    const localBranches = makeDropdownBranches();

    const remoteTrackSummary = buildBranchCreateSummary({
      snapshot: makeSnapshot(),
      currentSummary: makeCurrentSummary(),
      branchName: 'feature/login',
      startPointSelect: CUSTOM_START_POINT_SENTINEL,
      customStartPoint: 'refs/remotes/origin/feature/login',
      startPointKind: 'remote_tracking',
      trackUpstream: true,
      trackingUpstreamLabel: 'origin/feature/login',
      checkoutAfterCreate: true,
      localBranchItems: localBranches,
    });
    expect(remoteTrackSummary.sourceValue).toBe('origin/feature/login');
    expect(remoteTrackSummary.targetValue).toBe('feature/login');
    expect(remoteTrackSummary.strategyValue).toContain('本地跟踪分支');
    expect(remoteTrackSummary.targetDetail).toContain('自动建立上游跟踪');

    const detachedOid = 'cafebabe1234567890abcdef1234567890abcdef';
    const detachedStay = buildBranchCreateSummary({
      snapshot: makeSnapshot({ headKind: 'Detached', headBranch: null, headOid: detachedOid }),
      currentSummary: makeCurrentSummary({
        headKind: 'Detached',
        branchName: null,
        displayLabel: 'HEAD @ cafebab',
      }),
      branchName: 'feat/save-work',
      startPointSelect: CUSTOM_START_POINT_SENTINEL,
      customStartPoint: detachedOid,
      startPointKind: 'commit_oid',
      trackUpstream: false,
      trackingUpstreamLabel: null,
      checkoutAfterCreate: false,
      localBranchItems: localBranches,
    });
    expect(detachedStay.sourceValue).toBe('detached @ cafebab');
    expect(detachedStay.riskLevel).toBe('medium');
    expect(detachedStay.riskSummary).toContain('Detached HEAD');

    const unbornSummary = buildBranchCreateSummary({
      snapshot: makeSnapshot({
        headKind: 'Unborn',
        headBranch: 'main',
        headOid: null,
      }),
      currentSummary: makeCurrentSummary({
        headKind: 'Unborn',
        branchName: 'main',
        displayLabel: 'Unborn (main)',
      }),
      branchName: 'feat/first',
      startPointSelect: '',
      customStartPoint: '',
      startPointKind: 'auto',
      trackUpstream: false,
      trackingUpstreamLabel: null,
      checkoutAfterCreate: true,
      localBranchItems: [],
    });
    expect(unbornSummary.sourceValue).toContain('Unborn HEAD');
    expect(unbornSummary.riskLevel).toBe('medium');
    expect(unbornSummary.riskSummary).toContain('Unborn');

    // P1-1：分离头 commit_oid 模式打开后，切回当前 HEAD、切换本地分支或清空自定义起点时绝不输出残缺/截断“提交 ...”文案
    const detachedSnap = makeSnapshot({
      headKind: 'Detached',
      headBranch: null,
      headOid: detachedOid,
    });
    const detachedCurrentSummary = makeCurrentSummary({
      headKind: 'Detached',
      branchName: null,
      displayLabel: 'Detached @ cafebab',
    });

    const switchedToHead = buildBranchCreateSummary({
      snapshot: detachedSnap,
      currentSummary: detachedCurrentSummary,
      branchName: 'feat/from-head',
      startPointSelect: '',
      customStartPoint: '',
      startPointKind: 'commit_oid',
      trackUpstream: false,
      trackingUpstreamLabel: null,
      checkoutAfterCreate: true,
      localBranchItems: localBranches,
    });
    expect(switchedToHead.sourceLabel).toBe('起点（当前分离头）');
    expect(switchedToHead.sourceValue).toBe('detached @ cafebab');
    expect(switchedToHead.headline).not.toContain('提交 ');

    const switchedToLocal = buildBranchCreateSummary({
      snapshot: detachedSnap,
      currentSummary: detachedCurrentSummary,
      branchName: 'feat/from-main',
      startPointSelect: 'refs/heads/main',
      customStartPoint: '',
      startPointKind: 'commit_oid',
      trackUpstream: false,
      trackingUpstreamLabel: null,
      checkoutAfterCreate: true,
      localBranchItems: localBranches,
    });
    expect(switchedToLocal.sourceLabel).toBe('起点（本地分支）');
    expect(switchedToLocal.sourceValue).toBe('main');
    expect(switchedToLocal.headline).toBe('从 main 创建分支 feat/from-main');
    expect(switchedToLocal.headline).not.toContain('refs/he');

    const clearedCustom = buildBranchCreateSummary({
      snapshot: detachedSnap,
      currentSummary: detachedCurrentSummary,
      branchName: 'feat/cleared',
      startPointSelect: CUSTOM_START_POINT_SENTINEL,
      customStartPoint: '',
      startPointKind: 'commit_oid',
      trackUpstream: false,
      trackingUpstreamLabel: null,
      checkoutAfterCreate: true,
      localBranchItems: localBranches,
    });
    expect(clearedCustom.sourceLabel).toBe('起点（当前分离头）');
    expect(clearedCustom.sourceValue).toBe('detached @ cafebab');
    expect(clearedCustom.headline).not.toContain('提交 ');

    expect(
      resolveEffectiveStartPointKind({
        trackUpstreamMode: false,
        defaultStartPoint: detachedOid,
        defaultStartPointKind: 'commit_oid',
        effectiveRawStartPoint: detachedOid,
      }),
    ).toBe('commit_oid');
    expect(
      resolveEffectiveStartPointKind({
        trackUpstreamMode: false,
        defaultStartPoint: detachedOid,
        defaultStartPointKind: 'commit_oid',
        effectiveRawStartPoint: 'refs/heads/main',
      }),
    ).toBe('auto');
    expect(
      resolveEffectiveStartPointKind({
        trackUpstreamMode: false,
        defaultStartPoint: detachedOid,
        defaultStartPointKind: 'commit_oid',
        effectiveRawStartPoint: null,
      }),
    ).toBe('auto');
  });
});

describe('UI-6 · 操作结果反馈分类：拒绝/错误/取消绝不冒充成功与真实结果精准区分', () => {
  it('Merge 四态（快进 / 合并提交 / 已是最新 / 冲突）与 Rebase 三态严格区分且绝不冒充成功', () => {
    const baseOid = makeOid(1);
    const srcOid = makeOid(2);
    const mergeCommitOid = makeOid(3);

    const ff = classifyMergeOutcome({
      sourceDisplayRef: 'feature/login',
      targetHeadLabel: 'main',
      beforeHeadOid: baseOid,
      sourceTargetOid: srcOid,
      noFastForward: false,
      afterSnapshot: makeSnapshot({ stateVersion: 6, headOid: srcOid }),
    });
    expect(ff.resultKind).toBe('fast_forward');
    expect(ff.notice.level).toBe('success');
    expect(ff.notice.title).toContain('快进完成');

    const mc = classifyMergeOutcome({
      sourceDisplayRef: 'feature/login',
      targetHeadLabel: 'main',
      beforeHeadOid: baseOid,
      sourceTargetOid: srcOid,
      noFastForward: true,
      afterSnapshot: makeSnapshot({ stateVersion: 7, headOid: mergeCommitOid }),
    });
    expect(mc.resultKind).toBe('merge_commit');
    expect(mc.notice.level).toBe('success');
    expect(mc.notice.title).toContain('合并提交完成');

    const upToDate = classifyMergeOutcome({
      sourceDisplayRef: 'feature/login',
      targetHeadLabel: 'main',
      beforeHeadOid: baseOid,
      sourceTargetOid: srcOid,
      noFastForward: false,
      afterSnapshot: makeSnapshot({ stateVersion: 5, headOid: baseOid }),
    });
    expect(upToDate.resultKind).toBe('already_up_to_date');
    expect(upToDate.notice.level).toBe('warning');
    expect(upToDate.notice.category).toBe('already_up_to_date');
    expect(upToDate.notice.message).toContain('已是最新');

    const conflict = classifyMergeOutcome({
      sourceDisplayRef: 'feature/login',
      targetHeadLabel: 'main',
      beforeHeadOid: baseOid,
      sourceTargetOid: srcOid,
      noFastForward: false,
      afterSnapshot: makeSnapshot({
        stateVersion: 8,
        operationKind: 'Merging',
        conflictCount: 2,
        conflictedPaths: ['a.ts', 'b.ts'],
      }),
    });
    expect(conflict.resultKind).toBe('conflict');
    expect(conflict.notice.level).not.toBe('success');
    expect(conflict.notice.category).toBe('conflict');
    expect(conflict.notice.nextStep).toContain('Continue');
    expect(conflict.notice.nextStep).toContain('Abort');

    const rebaseUpToDate = classifyRebaseOutcome({
      ontoDisplayRef: 'main',
      targetHeadLabel: 'feature/login',
      beforeHeadOid: srcOid,
      afterSnapshot: makeSnapshot({ stateVersion: 5, headOid: srcOid }),
    });
    expect(rebaseUpToDate.resultKind).toBe('already_up_to_date');
    expect(rebaseUpToDate.notice.level).toBe('warning');
  });

  it('Continue / Skip / Abort 完成后给出独立清晰反馈；多步 Continue 遇后续冲突绝不冒充全部完成', () => {
    const mergeDone = classifyOperationExitOutcome({
      previousOperationKind: 'Merging',
      action: 'continue',
      afterSnapshot: makeSnapshot({ stateVersion: 10, operationKind: 'None', conflictCount: 0 }),
    });
    expect(mergeDone.completed).toBe(true);
    expect(mergeDone.notice.level).toBe('success');
    expect(mergeDone.notice.message).toContain('已继续并完成合并');

    const rebaseAborted = classifyOperationExitOutcome({
      previousOperationKind: 'Rebasing',
      action: 'abort',
      afterSnapshot: makeSnapshot({ stateVersion: 11, operationKind: 'None', conflictCount: 0 }),
    });
    expect(rebaseAborted.completed).toBe(true);
    expect(rebaseAborted.notice.level).toBe('success');
    expect(rebaseAborted.notice.message).toContain('已中止变基');
    expect(rebaseAborted.notice.message).toContain('恢复至操作前状态');

    const cherrySkipped = classifyOperationExitOutcome({
      previousOperationKind: 'CherryPicking',
      action: 'skip',
      afterSnapshot: makeSnapshot({ stateVersion: 12, operationKind: 'None', conflictCount: 0 }),
    });
    expect(cherrySkipped.completed).toBe(true);
    expect(cherrySkipped.notice.message).toContain('已跳过当前提交并完成拣选');

    const revertDone = classifyOperationExitOutcome({
      previousOperationKind: 'Reverting',
      action: 'continue',
      afterSnapshot: makeSnapshot({ stateVersion: 13, operationKind: 'None', conflictCount: 0 }),
    });
    expect(revertDone.completed).toBe(true);
    expect(revertDone.notice.message).toContain('已继续并完成回退');

    // 多步变基 Continue 后遇到下一提交的新冲突 -> 绝不报 success
    const rebaseNextConflict = classifyOperationExitOutcome({
      previousOperationKind: 'Rebasing',
      action: 'continue',
      afterSnapshot: makeSnapshot({
        stateVersion: 14,
        operationKind: 'Rebasing',
        operationStep: 2,
        operationTotal: 4,
        conflictCount: 1,
        conflictedPaths: ['src/step2.ts'],
      }),
    });
    expect(rebaseNextConflict.completed).toBe(false);
    expect(rebaseNextConflict.hasRemainingConflicts).toBe(true);
    expect(rebaseNextConflict.notice.level).toBe('warning');
    expect(rebaseNextConflict.notice.message).toContain('第 2 / 4 步');
    expect(rebaseNextConflict.notice.message).toContain('1 处未解决冲突');
    expect(rebaseNextConflict.notice.nextStep).toContain('Continue');
  });

  it('拒绝、错误、取消全场景分级准确且携带可执行下一步指引', () => {
    const cancelled = buildBranchCancelledNotice({
      actionLabel: '合并分支 feature/login',
      stateVersion: 9,
    });
    expect(cancelled.level).toBe('warning');
    expect(cancelled.category).toBe('cancelled');
    expect(cancelled.nextStep).toContain('未冒充');

    const dirtyRejected = classifyBranchCommandError('checkout', {
      code: 'RepoConflict',
      message: 'Your local changes to the following files would be overwritten',
      retryable: false,
      details: { reason: 'local_changes_would_be_overwritten' },
    });
    expect(dirtyRejected.level).toBe('error');
    expect(dirtyRejected.category).toBe('rejected');
    expect(dirtyRejected.nextStep).toContain('提交');

    const unmergedDelete = classifyBranchCommandError('delete', {
      code: 'GitCliFailed',
      message: "error: The branch 'feat/unmerged' is not fully merged.",
      retryable: false,
      details: null,
    });
    expect(unmergedDelete.level).toBe('error');
    expect(unmergedDelete.category).toBe('rejected');
    expect(unmergedDelete.nextStep).toContain('强制删除（-D）');

    const existsRejected = classifyBranchCommandError('create', {
      code: 'GitCliFailed',
      message: "fatal: a branch named 'main' already exists",
      retryable: false,
      details: null,
    });
    expect(existsRejected.level).toBe('error');
    expect(existsRejected.category).toBe('rejected');
    expect(existsRejected.nextStep).toContain('更换');

    const ffOnlyRejected = classifyBranchCommandError('merge', {
      code: 'GitCliFailed',
      message: 'fatal: Not possible to fast-forward, aborting.',
      retryable: false,
      details: null,
    });
    expect(ffOnlyRejected.level).toBe('error');
    expect(ffOnlyRejected.category).toBe('rejected');
    expect(ffOnlyRejected.nextStep).toContain('--no-ff');

    // 兼容文本推断与结构化解析
    expect(inferShellNoticeFromText('合并分支 feat 已取消。').level).toBe('warning');
    expect(inferShellNoticeFromText('检出 main 失败 [GitCliFailed]：错误').level).toBe('error');
    expect(resolveShellNoticeViewModel(cancelled)?.level).toBe('warning');
  });

  it('控制器集成：分支操作取消与多步 Continue 遇后续冲突均产生非成功反馈，绝不冒充完成', async () => {
    const repoId = 'repo-ui6-ctrl';
    const initialSnap = makeSnapshot({
      repoId,
      stateVersion: 2,
      indexVersion: 1,
      headBranch: 'main',
      headOid: makeOid(10),
    });
    const gen = repoStore.selectRepo(repoId);
    repoStore.applySnapshot(initialSnap, { generation: gen });

    let actionExitBehavior: 'conflict' | 'cancelled' | 'external_lock' | 'abort_ok' = 'conflict';
    const transport: IpcTransportAdapter = {
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        if (
          command === IPC_COMMANDS.REPO_BRANCH_CREATE ||
          command === IPC_COMMANDS.REPO_BRANCH_DELETE ||
          command === IPC_COMMANDS.REPO_MERGE_BRANCH
        ) {
          const cancelledErr: CommandError = {
            code: 'Cancelled',
            message: 'user cancelled',
            retryable: false,
            details: null,
            latestStateVersion: 2,
          };
          throw cancelledErr;
        }
        if (command === IPC_COMMANDS.ACTION_DISPATCH) {
          const actionId =
            typeof args?.actionId === 'string' ? args.actionId : '';
          if (actionExitBehavior === 'conflict' && actionId.startsWith('operation.exit:continue:')) {
            // 与真实 Rust 后端 operations.rs 一致：多步 Rebase --continue 命中下一步冲突时返回 Err(RepoConflict)
            const conflictErr: CommandError = {
              code: 'RepoConflict',
              message: 'CONFLICT (content): Merge conflict in src/step2-conflict.ts',
              retryable: false,
              details: { operationKind: 'Rebasing', conflictCount: 1 },
            };
            throw conflictErr;
          }
          if (actionExitBehavior === 'cancelled' && actionId.startsWith('operation.exit:skip:')) {
            const cancelErr: CommandError = {
              code: 'Cancelled',
              message: 'rebase skip cancelled by user',
              retryable: false,
              details: null,
              latestStateVersion: 6,
            };
            throw cancelErr;
          }
          if (actionExitBehavior === 'external_lock' && actionId.startsWith('operation.exit:skip:')) {
            const lockErr: CommandError = {
              code: 'ExternalLock',
              message: 'index.lock held while fetching https://alice:secret_tok_991@example.com/repo.git',
              retryable: true,
              details: null,
            };
            throw lockErr;
          }
          return null as T;
        }
        throw new Error(`Unexpected IPC command: ${command}`);
      },
    };
    setIpcTransportAdapter(transport);

    const activityController = createActivityController();
    const repoOperationState = createRepoOperationState();
    const structuredNotices: Array<ShellNoticePayload | null> = [];
    const branchDeps: BranchOperationDeps = {
      activityController,
      sanitizeToolbarError: (e) => e,
      invokeCancelBackendOperation: async () => {},
      isSameActiveRepoSession: (id, g) =>
        repoStore.activeRepoId === id && repoStore.selectionGeneration === g,
      isAnyOperationBusy: () => false,
      repoOperationState,
      setNotice: () => {},
      setStructuredNotice: (n) => {
        structuredNotices.push(n);
      },
      getHistoryRefName: () => null,
      setHistoryRefName: () => {},
      clearSelectedCommitOid: () => {},
      applyTransactionalRepoAndRefs: ({ snapshot, capturedGen }) => ({
        snapshotApplied: repoStore.applySnapshot(snapshot, { generation: capturedGen }),
        refsApplied: true,
      }),
      loadRefsForActiveRepo: async () => null,
      rescanRepoSnapshot: async () => repoStore.snapshot!,
      switchToWorkingCopyView: () => {},
      closeAllBranchDialogs: () => {},
      clearBranchDefaultStartPoint: () => {},
    };

    const writeOps = createBranchWriteOperations(branchDeps);
    const deleteOps = createBranchDeleteOperations(branchDeps);
    const mergeOps = createBranchMergeOperations(branchDeps);

    await writeOps.executeCreateBranch({
      repoId,
      name: 'feat/cancel-me',
      startPoint: null,
      checkoutAfterCreate: true,
    });
    expect(structuredNotices.at(-1)?.level).toBe('warning');
    expect(structuredNotices.at(-1)?.category).toBe('cancelled');

    await deleteOps.executeDeleteBranch({
      fullRefName: 'refs/heads/feat/old',
      shortName: 'feat/old',
      expectedOid: makeOid(99),
      force: false,
    });
    expect(structuredNotices.at(-1)?.level).toBe('warning');
    expect(structuredNotices.at(-1)?.category).toBe('cancelled');

    const mergeRes = await mergeOps.executeMergeOrRebaseBranch({
      mode: 'merge',
      refArg: 'refs/heads/feat/topic',
      displayRef: 'feat/topic',
    });
    expect(mergeRes.ok).toBe(false);
    expect(structuredNotices.at(-1)?.level).toBe('warning');
    expect(structuredNotices.at(-1)?.category).toBe('cancelled');

    // 多步 Rebase Continue 命中真实 Rust Err(RepoConflict) -> 冲突横幅与 warning 接管，不 throw、不写 repoStore.lastError
    const rebasingResolvedSnap = makeSnapshot({
      repoId,
      stateVersion: 5,
      indexVersion: 3,
      operationKind: 'Rebasing',
      operationStep: 1,
      operationTotal: 3,
      conflictCount: 0,
      conflictedPaths: [],
      allowedActions: makeAllowed({
        canContinueOperation: true,
        canSkipOperation: true,
        canAbortOperation: true,
      }),
    });
    const rebasingStep2ConflictSnap = makeSnapshot({
      repoId,
      stateVersion: 6,
      indexVersion: 4,
      operationKind: 'Rebasing',
      operationStep: 2,
      operationTotal: 3,
      conflictCount: 1,
      conflictedPaths: ['src/step2-conflict.ts'],
      allowedActions: makeAllowed({
        canContinueOperation: false,
        canSkipOperation: true,
        canAbortOperation: true,
      }),
    });
    const cleanAfterAbortSnap = makeSnapshot({
      repoId,
      stateVersion: 7,
      indexVersion: 5,
      operationKind: 'None',
      conflictCount: 0,
      conflictedPaths: [],
    });
    repoStore.applySnapshot(rebasingResolvedSnap, { generation: gen });

    let nextRescanSnap = rebasingStep2ConflictSnap;
    const exitNotices: Array<ShellNoticePayload | string | null> = [];
    const repoWriteOps = createRepoWriteOperations({
      activityController,
      repoOperationState,
      invokeCancelBackendOperation: async () => {},
      isSameActiveRepoSession: (id, g) =>
        repoStore.activeRepoId === id && repoStore.selectionGeneration === g,
      rescanRepoSnapshot: async () => {
        repoStore.applySnapshot(nextRescanSnap, { generation: gen });
        return nextRescanSnap;
      },
      syncStoresAfterSnapshotApplied: () => {},
      nextOperationId: (p) => `${p}-1`,
      setNotice: (n) => {
        exitNotices.push(n);
      },
    });

    actionExitBehavior = 'conflict';
    nextRescanSnap = rebasingStep2ConflictSnap;
    await expect(repoWriteOps.runRepoOperationExit('continue')).resolves.toBeUndefined();
    expect(repoStore.lastError).toBeNull();
    const lastExitNotice = exitNotices.at(-1);
    expect(typeof lastExitNotice).toBe('object');
    if (lastExitNotice && typeof lastExitNotice === 'object') {
      expect(lastExitNotice.level).toBe('warning');
      expect(lastExitNotice.category).toBe('conflict');
      expect(lastExitNotice.message).toContain('第 2 / 3 步');
    }

    // P1-2：Skip 后端返回 Err(Cancelled) -> 仅发 warning 取消通知并直接 return，不 throw、不写 repoStore.lastError
    actionExitBehavior = 'cancelled';
    await expect(repoWriteOps.runRepoOperationExit('skip')).resolves.toBeUndefined();
    expect(repoStore.lastError).toBeNull();
    const cancelExitNotice = exitNotices.at(-1);
    expect(typeof cancelExitNotice).toBe('object');
    if (cancelExitNotice && typeof cancelExitNotice === 'object') {
      expect(cancelExitNotice.level).toBe('warning');
      expect(cancelExitNotice.category).toBe('cancelled');
    }

    // P1-2：真实失败（ExternalLock）须经过脱敏写入 repoStore.lastError(source: operation_exit)，后续 Abort 成功自动清理
    actionExitBehavior = 'external_lock';
    await expect(repoWriteOps.runRepoOperationExit('skip')).rejects.toMatchObject({
      code: 'ExternalLock',
    });
    expect(repoStore.lastError?.code).toBe('ExternalLock');
    expect(repoStore.lastError?.message).not.toContain('secret_tok_991');

    actionExitBehavior = 'abort_ok';
    nextRescanSnap = cleanAfterAbortSnap;
    await expect(repoWriteOps.runRepoOperationExit('abort')).resolves.toBeUndefined();
    expect(repoStore.lastError).toBeNull();
    activityController.dispose();
  });

  it('P2-3：源分支在 Merge 确认前外部推进到新 OID B 并快进时，优先使用写后 response.refs 识别为快进完成', async () => {
    const repoId = 'repo-ui6-p23-ff';
    const oldHeadOid = makeOid(10);
    const staleSourceOidA = makeOid(20);
    const advancedSourceOidB = makeOid(30);

    const refsAfterMerge: RefTreeSnapshot = {
      ...makeRefsSnapshot(repoId),
      stateVersion: 6,
      headRef: 'refs/heads/main',
      headOid: advancedSourceOidB,
      localBranches: [
        makeRefEntry({
          fullName: 'refs/heads/main',
          shortName: 'main',
          targetOid: advancedSourceOidB,
          isHead: true,
        }),
        makeRefEntry({
          fullName: 'refs/heads/feature/login',
          shortName: 'feature/login',
          targetOid: advancedSourceOidB,
          isHead: false,
        }),
      ],
    };

    // 纯函数校验：支持完整引用与短名匹配，未命中才回退旧 OID
    expect(
      resolveLatestRefTargetOid(refsAfterMerge, 'refs/heads/feature/login', staleSourceOidA),
    ).toBe(advancedSourceOidB);
    expect(
      resolveLatestRefTargetOid(refsAfterMerge, 'feature/login', staleSourceOidA),
    ).toBe(advancedSourceOidB);
    expect(
      resolveLatestRefTargetOid(refsAfterMerge, 'refs/heads/missing', staleSourceOidA),
    ).toBe(staleSourceOidA);

    const gen = repoStore.selectRepo(repoId);
    repoStore.applySnapshot(
      makeSnapshot({
        repoId,
        stateVersion: 5,
        headBranch: 'main',
        headOid: oldHeadOid,
      }),
      { generation: gen },
    );

    const afterSnap = makeSnapshot({
      repoId,
      stateVersion: 6,
      headBranch: 'main',
      headOid: advancedSourceOidB,
    });
    setIpcTransportAdapter({
      async invoke<T>(command: string): Promise<T> {
        if (command === IPC_COMMANDS.REPO_MERGE_BRANCH) {
          return {
            operationId: 'merge-p23',
            snapshot: afterSnap,
            refs: refsAfterMerge,
          } as T;
        }
        throw new Error(`Unexpected IPC command: ${command}`);
      },
    });

    const activityController = createActivityController();
    const repoOperationState = createRepoOperationState();
    const notices: Array<ShellNoticePayload | null> = [];
    const mergeOps = createBranchMergeOperations({
      activityController,
      sanitizeToolbarError: (e) => e,
      invokeCancelBackendOperation: async () => {},
      isSameActiveRepoSession: (id, g) =>
        repoStore.activeRepoId === id && repoStore.selectionGeneration === g,
      isAnyOperationBusy: () => false,
      repoOperationState,
      setNotice: () => {},
      setStructuredNotice: (n) => {
        notices.push(n);
      },
      getHistoryRefName: () => null,
      setHistoryRefName: () => {},
      clearSelectedCommitOid: () => {},
      applyTransactionalRepoAndRefs: ({ snapshot, capturedGen }) => ({
        snapshotApplied: repoStore.applySnapshot(snapshot, { generation: capturedGen }),
        refsApplied: true,
      }),
      loadRefsForActiveRepo: async () => refsAfterMerge,
      rescanRepoSnapshot: async () => afterSnap,
      switchToWorkingCopyView: () => {},
      closeAllBranchDialogs: () => {},
      clearBranchDefaultStartPoint: () => {},
    });

    const res = await mergeOps.executeMergeOrRebaseBranch({
      mode: 'merge',
      refArg: 'refs/heads/feature/login',
      displayRef: 'feature/login',
      sourceTargetOid: staleSourceOidA,
      noFastForward: false,
    });
    expect(res.ok).toBe(true);
    expect(notices.at(-1)?.title).toBe('快进完成');
    expect(notices.at(-1)?.message).toContain('快进合并');
    expect(notices.at(-1)?.message).not.toContain('合并提交');
    activityController.dispose();
  });

  it('P1-3 与 P2-1：BranchDialogController 拦截已是当前 HEAD 检出，且写操作返回 null（忙碌跳过/取消）时保留弹窗与输入', async () => {
    const repoId = 'repo-ui6-dialog-ctrl';
    const detachedOid = 'abcdef0123456789abcdef0123456789abcdef01';
    const gen = repoStore.selectRepo(repoId);
    repoStore.applySnapshot(
      makeSnapshot({
        repoId,
        stateVersion: 4,
        headKind: 'Normal',
        headBranch: 'main',
        headOid: makeOid(101),
      }),
      { generation: gen },
    );

    let activeDialog: BranchOpDialogState | null = null;
    let checkoutInvocations = 0;
    let renameInvocations = 0;
    let deleteInvocations = 0;
    const refs = makeRefsSnapshot(repoId);

    const controller = createBranchDialogController({
      guardBranchRecoveryBlocked: () => false,
      isAnyOperationBusy: () => false,
      isCanNewBranchNow: () => true,
      isCanCreateBranchFromExplicitRefNow: () => true,
      isCanCheckoutBranchNow: () => true,
      getActiveRepoRefs: () => refs,
      getActiveLocalBranchNames: () => ['main', 'feature/login'],
      getBranchOpDialog: () => activeDialog,
      setBranchOpDialog: (d) => {
        activeDialog = d;
      },
      getBranchCreateOpenToken: () => 0,
      resetBranchCreateDialogState: () => {},
      openBranchCreateDialogState: () => 1,
      setNotice: () => {},
      switchToWorkingCopyView: () => {},
      sanitizeToolbarError: (e) => e,
      isSameActiveRepoSession: (id, g) =>
        repoStore.activeRepoId === id && repoStore.selectionGeneration === g,
      executeRenameBranch: async () => {
        renameInvocations += 1;
        return null;
      },
      executeDeleteBranch: async () => {
        deleteInvocations += 1;
        return null;
      },
      executeMergeOrRebaseBranch: async () => ({ ok: false, conflictTakeover: false }),
      executeCheckoutRef: async () => {
        checkoutInvocations += 1;
        return null;
      },
    });

    const fakeSubmitEvent = { preventDefault: () => {} } as SubmitEvent;

    // 1. P1-3：Normal 分支检出当前分支名 main 与完整路径 refs/heads/main 均拦截，零调用
    for (const sameHeadTarget of ['main', 'refs/heads/main']) {
      activeDialog = {
        kind: 'checkout',
        repoId,
        generation: gen,
        targetRef: sameHeadTarget,
        submitting: false,
        error: null,
      };
      await controller.handleBranchOpDialogSubmit(fakeSubmitEvent);
      expect(checkoutInvocations).toBe(0);
      expect(activeDialog).not.toBeNull();
    }

    // 2. P1-3：Detached HEAD 下输入当前分离头 OID 同样拦截，零调用
    repoStore.applySnapshot(
      makeSnapshot({
        repoId,
        stateVersion: 5,
        headKind: 'Detached',
        headBranch: null,
        headOid: detachedOid,
      }),
      { generation: gen },
    );
    activeDialog = {
      kind: 'checkout',
      repoId,
      generation: gen,
      targetRef: detachedOid,
      submitting: false,
      error: null,
    };
    await controller.handleBranchOpDialogSubmit(fakeSubmitEvent);
    expect(checkoutInvocations).toBe(0);
    expect(activeDialog).not.toBeNull();

    // 3. P2-1：Rename / Delete / Checkout 返回 null（忙碌跳过或后端取消）时保留弹窗与用户输入并复位 submitting
    activeDialog = {
      kind: 'rename',
      repoId,
      generation: gen,
      entry: makeRefEntry({ shortName: 'feature/login', fullName: 'refs/heads/feature/login' }),
      newName: 'feature/login-v2',
      touched: true,
      submitting: false,
      error: null,
    };
    await controller.handleBranchOpDialogSubmit(fakeSubmitEvent);
    expect(renameInvocations).toBe(1);
    expect(activeDialog?.kind).toBe('rename');
    if (activeDialog?.kind === 'rename') {
      expect(activeDialog.submitting).toBe(false);
      expect(activeDialog.newName).toBe('feature/login-v2');
    }

    activeDialog = {
      kind: 'delete',
      repoId,
      generation: gen,
      entry: makeRefEntry({ shortName: 'feature/login', fullName: 'refs/heads/feature/login' }),
      fullRefName: 'refs/heads/feature/login',
      expectedOid: makeOid(202),
      requiresReconfirmation: false,
      force: true,
      submitting: false,
      error: null,
    };
    await controller.handleBranchOpDialogSubmit(fakeSubmitEvent);
    expect(deleteInvocations).toBe(1);
    expect(activeDialog?.kind).toBe('delete');
    if (activeDialog?.kind === 'delete') {
      expect(activeDialog.submitting).toBe(false);
      expect(activeDialog.force).toBe(true);
    }

    activeDialog = {
      kind: 'checkout',
      repoId,
      generation: gen,
      targetRef: 'refs/heads/feature/login',
      submitting: false,
      error: null,
    };
    await controller.handleBranchOpDialogSubmit(fakeSubmitEvent);
    expect(checkoutInvocations).toBe(1);
    expect(activeDialog?.kind).toBe('checkout');
    if (activeDialog?.kind === 'checkout') {
      expect(activeDialog.submitting).toBe(false);
      expect(activeDialog.targetRef).toBe('refs/heads/feature/login');
    }
  });
});

describe('UI-6 · 冲突恢复视图模型（5 类状态、严格门控与步骤指引）', () => {
  it('覆盖 5 种冲突状态：Merge 绝不提供 Skip，未解决冲突严格禁 Continue，冲突清零切为就绪引导', () => {
    // 1. Merging 有冲突 -> 禁 Continue、无 Skip、步骤 1 为当前步
    const mergeConflictSnap = makeSnapshot({
      operationKind: 'Merging',
      conflictCount: 2,
      conflictedPaths: ['src/a.ts', 'src/b.ts'],
      allowedActions: makeAllowed({
        canContinueOperation: false,
        canSkipOperation: true, // 即使异常传入 true，Merge 也绝不渲染 Skip
        canAbortOperation: true,
      }),
    });
    const mergeConflictModel = buildStatusBannerModel(mergeConflictSnap, null);
    expect(mergeConflictModel.operation?.buttons.map((b) => b.action)).toEqual([
      'continue',
      'abort',
    ]);
    expect(
      mergeConflictModel.operation?.buttons.find((b) => b.action === 'continue')?.enabled,
    ).toBe(false);
    expect(
      mergeConflictModel.operation?.buttons.find((b) => b.action === 'continue')?.disabledReason,
    ).toContain('解决全部冲突');
    expect(mergeConflictModel.operation?.recoveryGuide.readyToContinue).toBe(false);
    expect(mergeConflictModel.operation?.recoveryGuide.skipHint).toBeNull();
    expect(mergeConflictModel.operation?.recoveryGuide.steps.map((s) => s.status)).toEqual([
      'current',
      'pending',
      'pending',
    ]);
    expect(mergeConflictModel.operation?.recoveryGuide.abortImpactNote).toContain('恢复至合并前状态');

    // 2. Merging 冲突全部清零 -> Continue 启用、步骤 1/2 done、步骤 3 current、依旧无 Skip
    const mergeReadySnap = makeSnapshot({
      operationKind: 'Merging',
      conflictCount: 0,
      conflictedPaths: [],
      allowedActions: makeAllowed({
        canContinueOperation: true,
        canSkipOperation: false,
        canAbortOperation: true,
      }),
    });
    const mergeReadyModel = buildStatusBannerModel(mergeReadySnap, null);
    expect(mergeReadyModel.operation?.buttons.map((b) => b.action)).toEqual(['continue', 'abort']);
    expect(
      mergeReadyModel.operation?.buttons.find((b) => b.action === 'continue')?.enabled,
    ).toBe(true);
    expect(mergeReadyModel.operation?.recoveryGuide.readyToContinue).toBe(true);
    expect(mergeReadyModel.operation?.recoveryGuide.steps.map((s) => s.status)).toEqual([
      'done',
      'done',
      'current',
    ]);

    // 3/4/5. Rebasing / CherryPicking / Reverting 均允许 Skip 且带步骤进度与 Skip 提示
    for (const kind of ['Rebasing', 'CherryPicking', 'Reverting'] as const) {
      const snap = makeSnapshot({
        operationKind: kind,
        operationStep: 2,
        operationTotal: 4,
        conflictCount: 1,
        conflictedPaths: ['src/conflict.ts'],
        allowedActions: makeAllowed({
          canContinueOperation: false,
          canSkipOperation: true,
          canAbortOperation: true,
        }),
      });
      const btns = getAllowedOperationButtons(snap);
      expect(btns.map((b) => b.action)).toEqual(['continue', 'skip', 'abort']);
      expect(btns.find((b) => b.action === 'continue')?.enabled).toBe(false);
      expect(btns.find((b) => b.action === 'skip')?.enabled).toBe(true);
      const guide = buildConflictRecoveryGuide({ kind, conflictCount: 1, canSkip: true });
      expect(guide.skipHint).not.toBeNull();
      expect(guide.readyToContinue).toBe(false);
    }

    // 5. 独立冲突（如 stash apply，operationKind === 'None'）
    const standaloneFile: FileStatusEntry = {
      repoPath: 'src/stash-conflict.ts',
      displayPath: 'src/stash-conflict.ts',
      indexStatus: 'Conflicted',
      worktreeStatus: 'Conflicted',
      oldPath: null,
      isConflicted: true,
    };
    const standaloneSnap = makeSnapshot({
      operationKind: 'None',
      conflictCount: 1,
      conflictedPaths: ['src/stash-conflict.ts'],
      files: [standaloneFile],
    });
    const standaloneModel = buildStatusBannerModel(standaloneSnap, null);
    expect(standaloneModel.operation).toBeNull();
    expect(standaloneModel.conflicts).not.toBeNull();
    expect(standaloneModel.conflicts?.recoveryGuide.kind).toBe('StandaloneConflict');
    expect(standaloneModel.conflicts?.recoveryGuide.steps).toHaveLength(3);
  });
});

describe('UI-6 · 静态红线、零硬编码样式与 src/app.css 三段主题 / 900px 窄窗 Token 对称性自检', () => {
  it('全部 UI-6 生产文件满足红线，且 app.css 中 --branch-* Token 三段对称、窄窗全收敛、零孤儿', () => {
    const ui6StyleComponents = [
      'src/app/BranchOpSummaryCard.svelte',
      'src/app/BranchOpDialog.svelte',
      'src/components/toolbar/BranchCreateDialog.svelte',
      'src/components/toolbar/BranchCreateFormFields.svelte',
      'src/app/ShellNotices.svelte',
      'src/components/working-copy/StatusBanner.svelte',
      'src/components/working-copy/StatusBannerOperationCards.svelte',
      'src/components/working-copy/StatusBannerErrorCard.svelte',
    ];
    const ui6LogicFiles = [
      'src/app/branch-dialog-summary.ts',
      'src/app/branch-operation-feedback.ts',
      'src/app/branch-dialog-model.ts',
      'src/app/branch-dialog-controller.ts',
      'src/app/branch-write-operations.ts',
      'src/app/branch-delete-operations.ts',
      'src/app/branch-merge-operations.ts',
      'src/app/branch-operation-support.ts',
      'src/app/repo-write-operations.ts',
      'src/components/toolbar/branchCreateDialogModel.ts',
      'src/components/working-copy/statusBannerTypes.ts',
      'src/components/working-copy/statusBannerModel.ts',
    ];

    for (const relPath of [...ui6StyleComponents, ...ui6LogicFiles]) {
      const source = fs.readFileSync(path.join(REPO_ROOT, relPath), 'utf8');
      expect(source, `Forbidden unsafe double assertion in ${relPath}`).not.toMatch(
        /\bas\s+unknown\s+as\b/,
      );
      expect(source, `Forbidden console.log/debug in ${relPath}`).not.toMatch(
        /\bconsole\.(?:log|debug)\s*\(/,
      );
      expect(source, `Forbidden @ts-ignore/expect-error/nocheck in ${relPath}`).not.toMatch(
        /@ts-(?:ignore|expect-error|nocheck)\b/,
      );
      expect(source, `Forbidden direct @tauri-apps/api import in ${relPath}`).not.toMatch(
        /@tauri-apps\/api/,
      );
    }

    for (const relPath of ui6StyleComponents) {
      const source = fs.readFileSync(path.join(REPO_ROOT, relPath), 'utf8');
      const styleMatch = /<style[^>]*>([\s\S]*?)<\/style>/i.exec(source);
      expect(styleMatch, `Missing <style> in ${relPath}`).not.toBeNull();
      const styleBody = (styleMatch?.[1] ?? '').replace(/\/\*[\s\S]*?\*\//g, '');
      expect(styleBody, `Hardcoded hex color in ${relPath}`).not.toMatch(/#[0-9a-fA-F]{3,8}\b/);
      expect(styleBody, `Hardcoded px/em in ${relPath}`).not.toMatch(/\b\d+(?:\.\d+)?(?:px|em)\b/);
    }

    const appCss = fs.readFileSync(path.join(REPO_ROOT, 'src/app.css'), 'utf8');
    const extractRuleBlock = (css: string, anchor: string): string => {
      const start = css.indexOf(anchor);
      expect(start, `Missing CSS block anchor: ${anchor}`).toBeGreaterThanOrEqual(0);
      const openBrace = css.indexOf('{', start);
      let depth = 0;
      for (let i = openBrace; i < css.length; i += 1) {
        if (css[i] === '{') {
          depth += 1;
        } else if (css[i] === '}') {
          depth -= 1;
          if (depth === 0) {
            return css.slice(openBrace + 1, i);
          }
        }
      }
      throw new Error(`CSS 块未闭合：${anchor}`);
    };

    const parseBranchTokens = (block: string): Map<string, string> => {
      const tokens = new Map<string, string>();
      for (const match of block.matchAll(/(--branch-[a-z0-9-]+)\s*:\s*([^;]+);/gi)) {
        tokens.set(match[1], match[2].trim());
      }
      return tokens;
    };

    const rootBlock = extractRuleBlock(appCss, ':root {');
    const compactBlock = extractRuleBlock(appCss, '@media (max-width: 960px)');
    const systemDarkBlock = extractRuleBlock(appCss, '@media (prefers-color-scheme: dark)');
    const explicitDarkBlock = extractRuleBlock(appCss, ':root[data-theme="dark"]');

    const rootTokens = parseBranchTokens(rootBlock);
    const compactTokens = parseBranchTokens(compactBlock);
    const systemDarkTokens = parseBranchTokens(systemDarkBlock);
    const explicitDarkTokens = parseBranchTokens(explicitDarkBlock);

    // 1. 系统深色与显式深色两段中所有 --branch-* 颜色 Token 键值 1:1 完全对称，且浅色 :root 全部具备
    const sysDarkKeys = [...systemDarkTokens.keys()].sort();
    const expDarkKeys = [...explicitDarkTokens.keys()].sort();
    expect(sysDarkKeys.length).toBeGreaterThanOrEqual(30);
    expect(sysDarkKeys).toEqual(expDarkKeys);
    for (const key of sysDarkKeys) {
      expect(systemDarkTokens.get(key), `Dark mismatch for ${key}`).toBe(
        explicitDarkTokens.get(key),
      );
      expect(rootTokens.has(key), `Light :root missing ${key}`).toBe(true);
    }

    // 2. 900px 窄窗收敛全部布局类 --branch-* Token
    const rootLayoutKeys = [...rootTokens.keys()]
      .filter((key) => !systemDarkTokens.has(key))
      .sort();
    const compactKeys = [...compactTokens.keys()].sort();
    expect(compactKeys.length).toBeGreaterThanOrEqual(14);
    expect(compactKeys).toEqual(rootLayoutKeys);

    // 3. 零孤儿 Token：每个在 src/app.css 定义的 --branch-* Token 都在 UI-6 组件源码中被真实消费
    const combinedSource = ui6StyleComponents
      .map((relPath) => fs.readFileSync(path.join(REPO_ROOT, relPath), 'utf8'))
      .join('\n');
    for (const token of rootTokens.keys()) {
      expect(
        combinedSource,
        `Orphan UI-6 CSS token defined in src/app.css but unused: ${token}`,
      ).toContain(token);
    }

    // 4. P1-4：冲突恢复横幅与冲突文件列表均具备高度上限与内部滚动退路，防 900px 窄窗挤压 FileList
    expect(rootTokens.has('--branch-recovery-max-height')).toBe(true);
    expect(rootTokens.has('--branch-conflict-list-max-height')).toBe(true);
    expect(compactTokens.has('--branch-recovery-max-height')).toBe(true);
    expect(compactTokens.has('--branch-conflict-list-max-height')).toBe(true);
    const statusBannerSource = fs.readFileSync(
      path.join(REPO_ROOT, 'src/components/working-copy/StatusBanner.svelte'),
      'utf8',
    );
    expect(statusBannerSource).toContain('max-height: var(--branch-recovery-max-height);');
    expect(statusBannerSource).toContain('overflow-y: auto;');
    const operationCardsSource = fs.readFileSync(
      path.join(REPO_ROOT, 'src/components/working-copy/StatusBannerOperationCards.svelte'),
      'utf8',
    );
    expect(operationCardsSource).toContain('max-height: var(--branch-conflict-list-max-height);');
    expect(operationCardsSource).toContain('overflow-y: auto;');

    // 5. P2-4：BranchCreateDialog 抽离后体量严格回落至低于基线 836 行
    const branchCreateLineCount = fs
      .readFileSync(
        path.join(REPO_ROOT, 'src/components/toolbar/BranchCreateDialog.svelte'),
        'utf8',
      )
      .split('\n').length;
    expect(branchCreateLineCount).toBeLessThan(836);
  });
});
