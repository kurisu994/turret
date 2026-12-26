// UI-5（工作区与提交）单元测试与静态红线 / 深浅主题 Token 对称性验收：
// 1. 目录与文件三态勾选/半选聚合、路径解析（含 Renamed 双路径与部分暂存单路径）、目录级动作协调器与选区提交计数一致性；
// 2. 双基准 Diff 语义描述、双侧半选探测与空态一键切换指引；
// 3. 提交表单原生文本撤销栈保护同步器（仅外部偏离时写入 DOM value）、正文折叠摘要、Hook 阶段诊断提取与不可提交原因门控；
// 4. 全部 UI-5 组件零非法断言/调试日志/硬编码 hex/px 与 src/app.css 三段主题及 900px 窄窗 `--wc-*` Token 1:1 对称性（零孤儿 Token）。

import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { render } from 'svelte/server';
import { describe, expect, it, vi } from 'vitest';
import type { AllowedActions, CommandError, FileStatusEntry, RepoSnapshot } from '$lib/ipc';
import { createDraftStore } from '$stores/draft.svelte';
import Composer from '../../src/components/working-copy/Composer.svelte';
import {
  computeDirectoryCheckboxState,
  evaluateDirectoryStageToggleEligibility,
  getDirectoryCheckboxActionLabel,
  resolveDirectoryToggleIntent,
  resolveDirectoryToggleTargetPaths,
  summarizeDirectoryEntries,
} from '../../src/components/working-copy/fileListDirModel';
import {
  buildFileTree,
  flattenVisibleFileItems,
  resolveFileListKeyAction,
} from '../../src/components/working-copy/fileListTree';
import { createFileListActionCoordinator } from '../../src/components/working-copy/fileListActions';
import {
  buildRenderedFileListRows,
  computeFileListSummaryCounts,
  getCheckboxAriaChecked,
} from '../../src/components/working-copy/fileListViewModel';
import {
  countCommitIncludedStagedFiles,
  extractHookStageDiagnostic,
  summarizeCollapsedBody,
  syncTextInputDomValue,
} from '../../src/components/working-copy/composerInputSync';
import {
  buildComposerDiagnostics,
  resolveCommitButtonLabel,
  resolveSubmitDisabledReason,
} from '../../src/components/working-copy/composerModel';
import {
  buildEmptyDiffBasisGuidance,
  describeDiffBasis,
  evaluateDiffBasisAvailability,
} from '../../src/components/diff-viewer/diffBasisModel';

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const REPO_ROOT = path.resolve(__dirname, '../..');

function makeFile(
  repoPath: string,
  overrides: Partial<FileStatusEntry> = {},
): FileStatusEntry {
  return {
    repoPath,
    displayPath: overrides.displayPath ?? repoPath,
    indexStatus: overrides.indexStatus ?? 'Unmodified',
    worktreeStatus: overrides.worktreeStatus ?? 'Modified',
    oldPath: overrides.oldPath ?? null,
    isConflicted: overrides.isConflicted ?? false,
  };
}

function makeAllowed(overrides: Partial<AllowedActions> = {}): AllowedActions {
  return {
    hasStagedChanges: true,
    canCommit: true,
    canStage: true,
    canUnstage: true,
    canContinueOperation: false,
    canSkipOperation: false,
    canAbortOperation: false,
    canCreateBranchAtHead: true,
    ...overrides,
  };
}

function makeRepoSnapshot(overrides: Partial<RepoSnapshot> = {}): RepoSnapshot {
  return {
    repoId: overrides.repoId ?? 'repo-ui5-unit',
    worktreePath: '/tmp/turret-ui5-unit',
    gitDirPath: '/tmp/turret-ui5-unit/.git',
    stateVersion: overrides.stateVersion ?? 4,
    indexVersion: overrides.indexVersion ?? 2,
    headKind: overrides.headKind ?? 'Normal',
    headBranch: overrides.headBranch ?? 'main',
    headOid: overrides.headOid ?? 'a'.repeat(40),
    operationKind: overrides.operationKind ?? 'None',
    operationStep: null,
    operationTotal: null,
    conflictCount: overrides.conflictCount ?? 0,
    conflictedPaths: overrides.conflictedPaths ?? [],
    files: overrides.files ?? [],
    allowedActions: makeAllowed(overrides.allowedActions),
  };
}

describe('UI-5 · 文件列表目录三态半选、勾选一致性与动作协调器', () => {
  it('准确聚合目录三态（全选 / 半选 / 未选），保留 Renamed 取消暂存双路径与半选单路径语义', () => {
    const stagedOnly = [
      makeFile('src/staged/a.ts', { indexStatus: 'Modified', worktreeStatus: 'Unmodified' }),
      makeFile('src/staged/new.ts', {
        indexStatus: 'Renamed',
        worktreeStatus: 'Unmodified',
        oldPath: 'src/staged/old.ts',
      }),
    ];
    const stagedSummary = summarizeDirectoryEntries(stagedOnly);
    expect(stagedSummary.checkboxState).toBe('checked');
    expect(getCheckboxAriaChecked(stagedSummary.checkboxState)).toBe('true');
    expect(stagedSummary.stagedCount).toBe(2);
    expect(stagedSummary.unstagedCount).toBe(0);
    expect(stagedSummary.stageablePaths).toEqual([]);
    expect(stagedSummary.unstageablePaths).toEqual([
      'src/staged/a.ts',
      'src/staged/old.ts',
      'src/staged/new.ts',
    ]);
    expect(resolveDirectoryToggleIntent(stagedSummary.checkboxState)).toBe('unstage');
    expect(
      resolveDirectoryToggleTargetPaths(
        stagedSummary.checkboxState,
        stagedSummary.stageablePaths,
        stagedSummary.unstageablePaths,
      ),
    ).toEqual(['src/staged/a.ts', 'src/staged/old.ts', 'src/staged/new.ts']);

    const unstagedOnly = [
      makeFile('src/unstaged/u1.ts', { indexStatus: 'Unmodified', worktreeStatus: 'Modified' }),
      makeFile('src/unstaged/u2.ts', { indexStatus: 'Untracked', worktreeStatus: 'Untracked' }),
    ];
    const unstagedSummary = summarizeDirectoryEntries(unstagedOnly);
    expect(unstagedSummary.checkboxState).toBe('unchecked');
    expect(getCheckboxAriaChecked(unstagedSummary.checkboxState)).toBe('false');
    expect(unstagedSummary.stagedCount).toBe(0);
    expect(unstagedSummary.unstagedCount).toBe(2);
    expect(unstagedSummary.stageablePaths).toEqual(['src/unstaged/u1.ts', 'src/unstaged/u2.ts']);
    expect(unstagedSummary.unstageablePaths).toEqual([]);
    expect(resolveDirectoryToggleIntent(unstagedSummary.checkboxState)).toBe('stage');

    // 部分暂存文件单独存在或与全暂存/未暂存混排时，目录必须进入半选（indeterminate / mixed）
    const partialMixed = [
      makeFile('src/mixed/partial.ts', { indexStatus: 'Modified', worktreeStatus: 'Modified' }),
      makeFile('src/mixed/done.ts', { indexStatus: 'Added', worktreeStatus: 'Unmodified' }),
      makeFile('src/mixed/todo.ts', { indexStatus: 'Unmodified', worktreeStatus: 'Modified' }),
      makeFile('src/mixed/conflict.ts', {
        indexStatus: 'Conflicted',
        worktreeStatus: 'Conflicted',
        isConflicted: true,
      }),
    ];
    const mixedSummary = summarizeDirectoryEntries(partialMixed);
    expect(mixedSummary.checkboxState).toBe('indeterminate');
    expect(getCheckboxAriaChecked(mixedSummary.checkboxState)).toBe('mixed');
    // 将提交数仅含非冲突且已暂存文件（partial + done = 2），绝不含冲突或纯未暂存
    expect(mixedSummary.stagedCount).toBe(2);
    expect(mixedSummary.unstagedCount).toBe(2);
    // 半选目录点击勾选 -> 暂存目录下剩余可暂存路径（partial + todo + conflict）
    expect(mixedSummary.stageablePaths).toEqual([
      'src/mixed/partial.ts',
      'src/mixed/todo.ts',
      'src/mixed/conflict.ts',
    ]);
    expect(mixedSummary.unstageablePaths).toEqual(['src/mixed/partial.ts', 'src/mixed/done.ts']);
    expect(
      getDirectoryCheckboxActionLabel(
        'src/mixed',
        'indeterminate',
        mixedSummary.stageablePaths.length,
        1,
      ),
    ).toContain('剩余 3 个');
    expect(
      getDirectoryCheckboxActionLabel(
        'src/mixed',
        'indeterminate',
        mixedSummary.stageablePaths.length,
        1,
      ),
    ).toContain('含 1 个冲突文件，暂存将标记冲突已解决');
    expect(getDirectoryCheckboxActionLabel('docs', 'unchecked', 2, 1)).toContain(
      '含 1 个冲突文件，暂存将标记冲突已解决',
    );
    expect(getDirectoryCheckboxActionLabel('src/staged', 'checked', 2, 0)).not.toContain('冲突');

    // 多层嵌套目录构建与展平向上递归聚合三态
    const tree = buildFileTree([...stagedOnly, ...unstagedOnly, ...partialMixed]);
    expect(tree).toHaveLength(1);
    const rootSrc = tree[0];
    expect(rootSrc.kind).toBe('dir');
    if (rootSrc.kind === 'dir') {
      expect(rootSrc.checkboxState).toBe('indeterminate');
      expect(rootSrc.stagedCount).toBe(4);
      expect(rootSrc.fileCount).toBe(8);
      expect(rootSrc.conflictCount).toBe(1);
    }

    const visibleRows = flattenVisibleFileItems([...stagedOnly, ...unstagedOnly], 'tree');
    const stagedDirRow = visibleRows.find(
      (row) => row.kind === 'dir' && row.dirPath === 'src/staged',
    );
    const unstagedDirRow = visibleRows.find(
      (row) => row.kind === 'dir' && row.dirPath === 'src/unstaged',
    );
    expect(stagedDirRow?.kind === 'dir' && stagedDirRow.checkboxState).toBe('checked');
    expect(unstagedDirRow?.kind === 'dir' && unstagedDirRow.checkboxState).toBe('unchecked');
    expect(computeDirectoryCheckboxState([])).toBe('unchecked');
  });

  it('顶部摘要计数与实际将提交集合严格一致，且渲染行模型准确计算目录资格与在途锁', () => {
    const files = [
      makeFile('a/staged.ts', { indexStatus: 'Added', worktreeStatus: 'Unmodified' }),
      makeFile('a/partial.ts', { indexStatus: 'Modified', worktreeStatus: 'Modified' }),
      makeFile('b/unstaged.ts', { indexStatus: 'Unmodified', worktreeStatus: 'Modified' }),
      makeFile('b/untracked.ts', { indexStatus: 'Untracked', worktreeStatus: 'Untracked' }),
      makeFile('c/conflict.ts', {
        indexStatus: 'Conflicted',
        worktreeStatus: 'Conflicted',
        isConflicted: true,
      }),
    ];

    const summary = computeFileListSummaryCounts(files);
    expect(summary).toEqual({
      stagedFileCount: 1,
      partialFileCount: 1,
      commitIncludedCount: 2,
      unstagedFileCount: 3,
      pureUnstagedFileCount: 2,
      conflictFileCount: 1,
    });
    expect(countCommitIncludedStagedFiles(files)).toBe(summary.commitIncludedCount);

    const rows = flattenVisibleFileItems(files, 'tree');
    const rendered = buildRenderedFileListRows({
      visibleRows: rows,
      hasActiveRepo: true,
      allowedActions: makeAllowed(),
      isBusy: false,
      effectiveSelectedPath: 'a/partial.ts',
      hasStageHandler: true,
      hasUnstageHandler: true,
      isPathInFlight: (p) => p === 'a/partial.ts',
    });

    const dirA = rendered.find((r) => r.kind === 'dir' && r.dirPath === 'a');
    const dirB = rendered.find((r) => r.kind === 'dir' && r.dirPath === 'b');
    expect(dirA?.kind === 'dir' && dirA.rowPending).toBe(true);
    expect(dirA?.kind === 'dir' && dirA.toggleEligibility.reason).toBe('in_flight');
    expect(dirB?.kind === 'dir' && dirB.rowPending).toBe(false);
    expect(dirB?.kind === 'dir' && dirB.toggleEligibility.allowed).toBe(true);

    // 能力门控：canStage=false / canUnstage=false 精准拦截目录操作
    expect(
      evaluateDirectoryStageToggleEligibility({
        dirPath: 'b',
        checkboxState: 'unchecked',
        stageablePaths: ['b/unstaged.ts'],
        unstageablePaths: [],
        hasRepo: true,
        allowedActions: makeAllowed({ canStage: false }),
        hasStageHandler: true,
        hasUnstageHandler: true,
      }),
    ).toEqual({ allowed: false, intent: 'stage', reason: 'cannot_stage' });

    expect(
      evaluateDirectoryStageToggleEligibility({
        dirPath: 'a',
        checkboxState: 'checked',
        stageablePaths: [],
        unstageablePaths: ['a/staged.ts'],
        hasRepo: true,
        allowedActions: makeAllowed({ canUnstage: false }),
        hasStageHandler: true,
        hasUnstageHandler: true,
      }),
    ).toEqual({ allowed: false, intent: 'unstage', reason: 'cannot_unstage' });
  });

  it('FileListActionCoordinator.runDirectoryStageToggle 防重入、失败回滚不伪造勾选并支持切仓隔离', async () => {
    const coordinator = createFileListActionCoordinator();
    coordinator.setRepoId('repo-dir-a');

    const stagedPathsCalls: string[][] = [];
    const unstagedPathsCalls: string[][] = [];

    let releaseStage!: () => void;
    let rejectStage!: (reason: CommandError) => void;
    const pendingStage = new Promise<void>((res, rej) => {
      releaseStage = res;
      rejectStage = rej;
    });

    const dirHalf = {
      dirPath: 'src/mod',
      checkboxState: 'indeterminate' as const,
      stageablePaths: ['src/mod/b.ts', 'src/mod/c.ts'],
      unstageablePaths: ['src/mod/a.ts'],
    };

    const firstRun = coordinator.runDirectoryStageToggle(
      dirHalf,
      {
        onStagePaths: async (paths) => {
          stagedPathsCalls.push(paths);
          await pendingStage;
        },
        onUnstagePaths: async (paths) => {
          unstagedPathsCalls.push(paths);
        },
      },
      { repoId: 'repo-dir-a', hasRepo: true, allowedActions: makeAllowed() },
    );

    expect(coordinator.getState().pendingPaths).toEqual(['src/mod/b.ts', 'src/mod/c.ts']);
    expect(coordinator.getState().optimisticCheckboxMutated).toBe(false);

    // 同目录在途重复点击必须被跳过
    const duplicate = await coordinator.runDirectoryStageToggle(
      dirHalf,
      {
        onStagePaths: async (paths) => {
          stagedPathsCalls.push(paths);
        },
      },
      { repoId: 'repo-dir-a', hasRepo: true, allowedActions: makeAllowed() },
    );
    expect(duplicate.skipped).toBe(true);
    expect(stagedPathsCalls).toHaveLength(1);

    // 失败后清理 pending、记录错误且绝不伪造勾选
    rejectStage({
      code: 'ExternalLock',
      message: '外部 index.lock 阻塞目录暂存',
      retryable: true,
      details: null,
    });
    const failedOutcome = await firstRun;
    expect(failedOutcome.ok).toBe(false);
    expect(failedOutcome.error?.code).toBe('ExternalLock');
    expect(coordinator.getState().pendingPaths).toEqual([]);
    expect(coordinator.getState().lastActionError?.message).toContain('index.lock');
    expect(coordinator.getState().optimisticCheckboxMutated).toBe(false);

    // 全选目录点击取消暂存：精确传递 unstageablePaths
    const dirChecked = {
      dirPath: 'src/done',
      checkboxState: 'checked' as const,
      stageablePaths: [],
      unstageablePaths: ['src/done/old.ts', 'src/done/new.ts'],
    };
    const unstageRes = await coordinator.runDirectoryStageToggle(
      dirChecked,
      {
        onUnstagePaths: async (paths) => {
          unstagedPathsCalls.push(paths);
        },
      },
      { repoId: 'repo-dir-a', hasRepo: true, allowedActions: makeAllowed() },
    );
    expect(unstageRes.ok).toBe(true);
    expect(unstageRes.intent).toBe('unstage');
    expect(unstagedPathsCalls).toEqual([['src/done/old.ts', 'src/done/new.ts']]);

    // 切仓隔离：在途期间切换到 repo-dir-b，旧目录返回结果自动标为 stale 绝不污染新仓
    let resolveStale!: () => void;
    const stalePromise = new Promise<void>((res) => {
      resolveStale = res;
    });
    const staleRun = coordinator.runDirectoryStageToggle(
      dirHalf,
      { onStagePaths: () => stalePromise },
      { repoId: 'repo-dir-a', hasRepo: true, allowedActions: makeAllowed() },
    );
    coordinator.setRepoId('repo-dir-b');
    resolveStale();
    const staleRes = await staleRun;
    expect(staleRes.stale).toBe(true);
    expect(coordinator.getState().repoId).toBe('repo-dir-b');
    expect(coordinator.getState().lastActionError).toBeNull();
    void releaseStage;
  });

  it('树形视图目录行 Space 键按目录资格门控触发三态暂存/取消暂存，且与 ArrowLeft/ArrowRight/Enter 互不冲突', () => {
    const files = [
      makeFile('src/staged/a.ts', { indexStatus: 'Modified', worktreeStatus: 'Unmodified' }),
      makeFile('src/mixed/done.ts', { indexStatus: 'Added', worktreeStatus: 'Unmodified' }),
      makeFile('src/mixed/todo.ts', { indexStatus: 'Unmodified', worktreeStatus: 'Modified' }),
      makeFile('docs/conflict.md', {
        indexStatus: 'Conflicted',
        worktreeStatus: 'Conflicted',
        isConflicted: true,
      }),
    ];
    const rows = flattenVisibleFileItems(files, 'tree');

    // 半选目录按 Space -> 触发目录级 stage
    const mixedAction = resolveFileListKeyAction(
      rows,
      'dir:src/mixed',
      { key: ' ', code: 'Space' },
      {
        hasRepo: true,
        allowedActions: makeAllowed(),
        hasStageHandler: true,
        hasUnstageHandler: true,
      },
    );
    expect(mixedAction.type).toBe('toggle_dir_stage');
    if (mixedAction.type === 'toggle_dir_stage') {
      expect(mixedAction.intent).toBe('stage');
      expect(mixedAction.row.dirPath).toBe('src/mixed');
      expect(mixedAction.row.stageablePaths).toEqual(['src/mixed/todo.ts']);
    }

    // 全选目录按 Space -> 触发目录级 unstage
    const stagedAction = resolveFileListKeyAction(
      rows,
      'dir:src/staged',
      { key: ' ', code: 'Space' },
      {
        hasRepo: true,
        allowedActions: makeAllowed(),
        hasStageHandler: true,
        hasUnstageHandler: true,
      },
    );
    expect(stagedAction.type).toBe('toggle_dir_stage');
    if (stagedAction.type === 'toggle_dir_stage') {
      expect(stagedAction.intent).toBe('unstage');
      expect(stagedAction.row.unstageablePaths).toEqual(['src/staged/a.ts']);
    }

    // 门控校验：canStage=false / canUnstage=false / 无仓 / 忙碌 / 在途 / repeat 均返回 none
    expect(
      resolveFileListKeyAction(
        rows,
        'dir:src/mixed',
        { key: ' ', code: 'Space' },
        {
          hasRepo: true,
          allowedActions: makeAllowed({ canStage: false }),
          hasStageHandler: true,
        },
      ),
    ).toEqual({ type: 'none' });
    expect(
      resolveFileListKeyAction(
        rows,
        'dir:src/staged',
        { key: ' ', code: 'Space' },
        {
          hasRepo: true,
          allowedActions: makeAllowed({ canUnstage: false }),
          hasUnstageHandler: true,
        },
      ),
    ).toEqual({ type: 'none' });
    expect(
      resolveFileListKeyAction(
        rows,
        'dir:src/mixed',
        { key: ' ', code: 'Space' },
        {
          hasRepo: true,
          allowedActions: makeAllowed(),
          isPending: (p) => p === 'src/mixed/todo.ts',
          hasStageHandler: true,
        },
      ),
    ).toEqual({ type: 'none' });
    expect(
      resolveFileListKeyAction(
        rows,
        'dir:src/mixed',
        { key: ' ', code: 'Space', repeat: true },
        { hasRepo: true, allowedActions: makeAllowed(), hasStageHandler: true },
      ),
    ).toEqual({ type: 'none' });

    // ArrowLeft / ArrowRight / Enter 仍负责目录折叠与展开，互不冲突
    expect(resolveFileListKeyAction(rows, 'dir:src/mixed', { key: 'ArrowLeft' })).toEqual({
      type: 'collapse_dir',
      dirPath: 'src/mixed',
    });
    expect(resolveFileListKeyAction(rows, 'dir:src/mixed', { key: 'Enter' })).toEqual({
      type: 'toggle_dir',
      dirPath: 'src/mixed',
    });
    const collapsed = flattenVisibleFileItems(files, 'tree', ['src/mixed']);
    expect(resolveFileListKeyAction(collapsed, 'dir:src/mixed', { key: 'ArrowRight' })).toEqual({
      type: 'expand_dir',
      dirPath: 'src/mixed',
    });

    // 渲染行模型中含冲突目录的复选框文案显式提醒冲突数量与标记已解决语义
    const rendered = buildRenderedFileListRows({
      visibleRows: rows,
      hasActiveRepo: true,
      allowedActions: makeAllowed(),
      isBusy: false,
      effectiveSelectedPath: null,
      hasStageHandler: true,
      hasUnstageHandler: true,
      isPathInFlight: () => false,
    });
    const docsDir = rendered.find((row) => row.kind === 'dir' && row.dirPath === 'docs');
    expect(docsDir?.kind === 'dir' && docsDir.checkboxActionLabel).toContain(
      '含 1 个冲突文件，暂存将标记冲突已解决',
    );
  });
});

describe('UI-5 · 双基准 Diff 语义标识、半选双侧检测与空态切换指引', () => {
  it('准确识别纯已暂存、纯未暂存、半选双侧与冲突文件，并输出清晰的双基准语义与空态切换建议', () => {
    const partialAvail = evaluateDiffBasisAvailability(
      makeFile('src/dual.ts', { indexStatus: 'Modified', worktreeStatus: 'Modified' }),
    );
    expect(partialAvail).toEqual({
      hasStaged: true,
      hasUnstaged: true,
      isConflicted: false,
      isPartiallyStaged: true,
    });

    const stagedOnlyAvail = evaluateDiffBasisAvailability(
      makeFile('src/staged.ts', { indexStatus: 'Added', worktreeStatus: 'Unmodified' }),
    );
    expect(stagedOnlyAvail.hasStaged).toBe(true);
    expect(stagedOnlyAvail.hasUnstaged).toBe(false);
    expect(stagedOnlyAvail.isPartiallyStaged).toBe(false);

    const unstagedOnlyAvail = evaluateDiffBasisAvailability(
      makeFile('src/work.ts', { indexStatus: 'Unmodified', worktreeStatus: 'Modified' }),
    );
    expect(unstagedOnlyAvail.hasStaged).toBe(false);
    expect(unstagedOnlyAvail.hasUnstaged).toBe(true);

    const conflictAvail = evaluateDiffBasisAvailability(
      makeFile('src/c.ts', {
        indexStatus: 'Conflicted',
        worktreeStatus: 'Conflicted',
        isConflicted: true,
      }),
    );
    expect(conflictAvail.isConflicted).toBe(true);
    expect(conflictAvail.isPartiallyStaged).toBe(false);

    const stagedDesc = describeDiffBasis('Staged');
    expect(stagedDesc.rangeLabel).toBe('Index vs HEAD');
    expect(stagedDesc.commitScopeLabel).toContain('将纳入本次提交');

    const unstagedDesc = describeDiffBasis('Unstaged');
    expect(unstagedDesc.rangeLabel).toBe('Worktree vs Index');
    expect(unstagedDesc.commitScopeLabel).toContain('仅在工作区');

    // 空态双向切换指引
    const emptyStaged = buildEmptyDiffBasisGuidance('Staged', unstagedOnlyAvail);
    expect(emptyStaged.recommendedBasis).toBe('Unstaged');
    expect(emptyStaged.recommendedActionLabel).toContain('未暂存');

    const emptyUnstaged = buildEmptyDiffBasisGuidance('Unstaged', stagedOnlyAvail);
    expect(emptyUnstaged.recommendedBasis).toBe('Staged');
    expect(emptyUnstaged.recommendedActionLabel).toContain('已暂存');

    const emptyCommit = buildEmptyDiffBasisGuidance('Commit', partialAvail);
    expect(emptyCommit.recommendedBasis).toBeNull();

    // 冲突文件双基准空态：优先提示未解决冲突与外部编辑器解决流程，绝不误报“内容一致”
    const conflictStaged = buildEmptyDiffBasisGuidance('Staged', conflictAvail);
    expect(conflictStaged.headline).toContain('未解决冲突');
    expect(conflictStaged.detail).toContain('外部编辑器');
    expect(conflictStaged.detail).toContain('暂存');
    expect(conflictStaged.detail).not.toContain('一致');
    expect(conflictStaged.recommendedBasis).toBeNull();

    const conflictUnstaged = buildEmptyDiffBasisGuidance('Unstaged', conflictAvail);
    expect(conflictUnstaged.headline).toContain('未解决冲突');
    expect(conflictUnstaged.detail).toContain('外部编辑器');
    expect(conflictUnstaged.detail).not.toContain('一致');
    expect(conflictUnstaged.recommendedBasis).toBeNull();
  });
});

describe('UI-5 · 原生撤销栈保护、Body 折叠摘要、Hook 阶段诊断与不可提交门控', () => {
  it('syncTextInputDomValue 在值相同时零次触发 DOM setter，仅在外部变更时同步写入', () => {
    let internalValue = 'initial draft';
    const setSpy = vi.fn((next: string) => {
      internalValue = next;
    });
    const fakeInput = {
      get value() {
        return internalValue;
      },
      set value(next: string) {
        setSpy(next);
      },
    };

    // 值一致（例如用户刚输入完同文本或快照刷新）-> 绝不写入，零次调用 setter
    expect(syncTextInputDomValue(fakeInput, 'initial draft')).toBe(false);
    expect(setSpy).not.toHaveBeenCalled();

    // 外部状态变化（切仓 / Amend 回填 / AI 采纳 / 提交成功清空）-> 精确写入 1 次
    expect(syncTextInputDomValue(fakeInput, 'amended from HEAD')).toBe(true);
    expect(setSpy).toHaveBeenCalledTimes(1);
    expect(internalValue).toBe('amended from HEAD');

    // 再次同步相同值 -> 仍为 0 次额外写入
    expect(syncTextInputDomValue(fakeInput, 'amended from HEAD')).toBe(false);
    expect(setSpy).toHaveBeenCalledTimes(1);
    expect(syncTextInputDomValue(null, 'noop')).toBe(false);
  });

  it('summarizeCollapsedBody 准确统计空正文与多行正文行数', () => {
    expect(summarizeCollapsedBody('')).toEqual({
      hasContent: false,
      lineCount: 0,
      summaryText: '详细说明已收起（可选填写）',
    });
    const multi = summarizeCollapsedBody('第一行\r\n第二行\n第三行');
    expect(multi.hasContent).toBe(true);
    expect(multi.lineCount).toBe(3);
    expect(multi.summaryText).toContain('3 行');
  });

  it('extractHookStageDiagnostic 与 buildComposerDiagnostics 严格门控 HookFailed、分层提取阶段并基于真实 indexVersion 判定暂存区修改', async () => {
    // 正例：pre-commit 修改暂存区后失败（submittedIndexVersion=2 -> latestIndexVersion=3）且严格脱敏
    const preCommitErr: CommandError = {
      code: 'HookFailed',
      message: 'Git pre-commit hook failed: blocked (Authorization: Bearer sk-secret-1234567890)',
      retryable: true,
      details: {
        hookStage: 'pre-commit',
        stderr: 'pre-commit: eslint failed with key=sk-ant-secret1234567890',
      },
      latestStateVersion: 5,
      latestIndexVersion: 3,
    };

    const diagPreCommit = buildComposerDiagnostics({
      isRepoBindingMismatch: false,
      submitting: false,
      refreshInFlight: false,
      requiresRefreshReview: true,
      amendBaselineError: null,
      streamError: null,
      lastError: preCommitErr,
      lastErrorStderr: 'pre-commit: eslint failed with key=sk-ant-secret1234567890',
      hookLogs: ['running pre-commit hook...', 'https://user:pass1234@git.example.com/repo.git'],
      submittedIndexVersion: 2,
      latestIndexVersion: 3,
    });

    expect(diagPreCommit.hookStage).toEqual({
      stage: 'pre-commit',
      label: 'pre-commit 钩子',
      modifiedIndex: true,
    });
    expect(diagPreCommit.sanitizedLastError?.message).not.toContain('sk-secret-1234567890');
    expect(diagPreCommit.sanitizedLastErrorStderr).not.toContain('sk-ant-secret1234567890');
    expect(diagPreCommit.sanitizedHookLogs.join('\n')).not.toContain('pass1234');

    // 用户确认最新快照清除 requiresRefreshReview 后，只要错误仍存在，modifiedIndex 事实语义绝不凭空消失
    const diagAfterAck = buildComposerDiagnostics({
      isRepoBindingMismatch: false,
      submitting: false,
      refreshInFlight: false,
      requiresRefreshReview: false,
      amendBaselineError: null,
      streamError: null,
      lastError: preCommitErr,
      lastErrorStderr: 'pre-commit: eslint failed',
      hookLogs: ['running pre-commit hook...'],
      submittedIndexVersion: 2,
      latestIndexVersion: 3,
    });
    expect(diagAfterAck.hookStage).toEqual({
      stage: 'pre-commit',
      label: 'pre-commit 钩子',
      modifiedIndex: true,
    });

    // 反例 1：commit-msg 纯校验拒绝，真实后端写后重扫使 stateVersion 递增（requiresRefreshReview=true）但 indexVersion 不变 -> modifiedIndex 必须为 false
    const diagCommitMsgNoIndexChange = buildComposerDiagnostics({
      isRepoBindingMismatch: false,
      submitting: false,
      refreshInFlight: false,
      requiresRefreshReview: true,
      amendBaselineError: null,
      streamError: null,
      lastError: {
        code: 'HookFailed',
        message: 'Git commit-msg hook failed: Conventional Commit header required',
        retryable: true,
        details: null,
        latestStateVersion: 6,
        latestIndexVersion: 3,
      },
      lastErrorStderr: '.git/hooks/commit-msg: Conventional Commit header required',
      hookLogs: [],
      submittedIndexVersion: 3,
      latestIndexVersion: 3,
    });
    expect(diagCommitMsgNoIndexChange.hookStage).toEqual({
      stage: 'commit-msg',
      label: 'commit-msg 钩子',
      modifiedIndex: false,
    });

    // 反例 3a：多 Hook 串联（pre-commit 通过输出日志，随后 commit-msg 失败，后端 trace2 权威前缀精准归因 commit-msg）
    const multiHookTrace2 = extractHookStageDiagnostic({
      error: {
        code: 'HookFailed',
        message: 'Git commit-msg hook failed: [pre-commit] lint passed\nmissing ticket prefix',
        retryable: true,
        details: null,
        latestStateVersion: 6,
        latestIndexVersion: 3,
      },
      stderr: '[pre-commit] lint passed\nmissing ticket prefix',
      hookLogs: ['husky - pre-commit passed', '[pre-commit] lint passed'],
      submittedIndexVersion: 3,
      latestIndexVersion: 3,
    });
    expect(multiHookTrace2).toEqual({
      stage: 'commit-msg',
      label: 'commit-msg 钩子',
      modifiedIndex: false,
    });

    // 反例 3b：结构化 details.hookStage 权威字段优先于前序 pre-commit 日志
    const multiHookDetails = extractHookStageDiagnostic({
      error: {
        code: 'HookFailed',
        message: 'Git commit hook failed',
        retryable: true,
        details: { hookStage: 'commit-msg' },
      },
      stderr: '[pre-commit] passed',
      hookLogs: ['[pre-commit] passed'],
      submittedIndexVersion: 3,
      latestIndexVersion: 3,
    });
    expect(multiHookDetails?.stage).toBe('commit-msg');

    // 反例 3c：无权威字段/trace2 前缀时，stderr/hookLogs 按最后出现位置提取，不被前序 pre-commit 覆盖
    const multiHookLastMatch = extractHookStageDiagnostic({
      error: {
        code: 'HookFailed',
        message: 'Git commit hook failed',
        retryable: true,
        details: null,
      },
      stderr: '[pre-commit] lint ok\n.git/hooks/commit-msg: invalid header',
      hookLogs: ['[pre-commit] lint ok', '.git/hooks/commit-msg: invalid header'],
      submittedIndexVersion: 3,
      latestIndexVersion: 3,
    });
    expect(multiHookLastMatch?.stage).toBe('commit-msg');

    // 边界：prepare-commit-msg 内部不得误匹配为 commit-msg
    const prepareCommitMsg = extractHookStageDiagnostic({
      error: {
        code: 'HookFailed',
        message: 'Git commit hook failed',
        retryable: true,
        details: null,
      },
      stderr: '[pre-commit] ok\n.git/hooks/prepare-commit-msg: template error',
      hookLogs: [],
      submittedIndexVersion: 2,
      latestIndexVersion: 2,
    });
    expect(prepareCommitMsg?.stage).toBe('prepare-commit-msg');

    // 反例 4：pre-commit 通过输出日志，但后续因 GitCliFailed（GPG 签名失败）或 ExternalLock 失败 -> 必须返回 null，绝不误挂 Hook 徽章
    const gpgFailAfterPreCommit = extractHookStageDiagnostic({
      error: {
        code: 'GitCliFailed',
        message: 'git commit failed: error: gpg failed to sign the data',
        retryable: false,
        details: null,
      },
      stderr: 'error: gpg failed to sign the data',
      hookLogs: ['[pre-commit] lint passed'],
      submittedIndexVersion: 2,
      latestIndexVersion: 2,
    });
    expect(gpgFailAfterPreCommit).toBeNull();

    expect(
      extractHookStageDiagnostic({
        error: {
          code: 'ExternalLock',
          message: 'External Git lock prevented commit',
          retryable: true,
          details: null,
        },
        stderr: 'pre-commit ok',
        hookLogs: ['pre-commit ok'],
        submittedIndexVersion: 2,
        latestIndexVersion: 3,
      }),
    ).toBeNull();

    // DraftStore 端到端验证：commit-msg 仅递增 stateVersion（indexVersion 不变）vs pre-commit 递增 indexVersion
    const hookDraft = createDraftStore({ repoId: 'repo-hook-index', indexVersion: 2 });
    hookDraft.setSubject('feat: test hook index version');
    await hookDraft.commit(
      { repoId: 'repo-hook-index', stateVersion: 4, indexVersion: 2 },
      async () => {
        const err: CommandError = {
          code: 'HookFailed',
          message: 'Git pre-commit hook failed: formatted files',
          retryable: true,
          details: null,
          latestStateVersion: 5,
          latestIndexVersion: 3,
        };
        throw err;
      },
      {
        refreshSnapshot: async () =>
          makeRepoSnapshot({ repoId: 'repo-hook-index', stateVersion: 5, indexVersion: 3 }),
      },
    );
    expect(hookDraft.requiresRefreshReview).toBe(true);
    expect(hookDraft.lastFailedSubmittedIndexVersion).toBe(2);
    expect(hookDraft.lastFailedLatestIndexVersion).toBe(3);
    // 确认最新快照清除 requiresRefreshReview 后，错误基准与最新 indexVersion 仍保持准确
    expect(hookDraft.acknowledgeSnapshotRefresh()).toBe(true);
    expect(hookDraft.requiresRefreshReview).toBe(false);
    expect(hookDraft.lastFailedSubmittedIndexVersion).toBe(2);
    expect(hookDraft.lastFailedLatestIndexVersion).toBe(3);

    // 下一次提交 commit-msg 失败（stateVersion 5 -> 6，indexVersion 保持 3）
    await hookDraft.commit(
      { repoId: 'repo-hook-index', stateVersion: 5, indexVersion: 3 },
      async () => {
        const err: CommandError = {
          code: 'HookFailed',
          message: 'Git commit-msg hook failed: bad header',
          retryable: true,
          details: null,
          latestStateVersion: 6,
          latestIndexVersion: 3,
        };
        throw err;
      },
      {
        refreshSnapshot: async () =>
          makeRepoSnapshot({ repoId: 'repo-hook-index', stateVersion: 6, indexVersion: 3 }),
      },
    );
    expect(hookDraft.requiresRefreshReview).toBe(true);
    expect(hookDraft.lastFailedSubmittedIndexVersion).toBe(3);
    expect(hookDraft.lastFailedLatestIndexVersion).toBe(3);
    // 后续外部手工暂存产生 indexVersion=4 到达，绝不反写旧 commit-msg 错误的 modifiedIndex
    hookDraft.applyRefreshedSnapshot(
      makeRepoSnapshot({ repoId: 'repo-hook-index', stateVersion: 7, indexVersion: 4 }),
    );
    expect(hookDraft.lastFailedLatestIndexVersion).toBe(3);
    hookDraft.dispose();

    // 主按钮文案与不可提交原因清晰完备
    expect(resolveCommitButtonLabel(false, false, false)).toBe('Commit');
    expect(resolveCommitButtonLabel(false, true, false)).toBe('Amend Commit');
    expect(resolveCommitButtonLabel(false, true, true)).toBe('Amend（仅改说明）');
    expect(resolveCommitButtonLabel(true, false, false)).toBe('提交中...');

    const emptySubjectReason = resolveSubmitDisabledReason({
      submitting: false,
      refreshInFlight: false,
      displayAmendLoading: false,
      isBusy: false,
      isRepoBindingMismatch: false,
      effectiveSnapshot: makeRepoSnapshot(),
      requiresRefreshReview: false,
      snapshotAppliedForReview: false,
      minRequiredStateVersion: null,
      minRequiredIndexVersion: null,
      displayAmend: false,
      amendDisabledReason: null,
      isAmendReady: false,
      amendNotReadyReason: null,
      hasStagedChanges: true,
      displayAmendBaseline: null,
      hasSubject: false,
    });
    expect(emptySubjectReason).toContain('提交标题');

    // 跨仓草稿隔离与提交失败保稿
    const draft = createDraftStore('repo-a');
    draft.setSubject('repo A subject');
    draft.setBody('repo A body');
    draft.resetForRepoSwitch('repo-b', 1);
    expect(draft.subject).toBe('');
    draft.setSubject('repo B subject');
    draft.resetForRepoSwitch('repo-a', 1);
    expect(draft.subject).toBe('repo A subject');
    expect(draft.body).toBe('repo A body');
  });

  it('ComposerFormFields SSR 输出标准 <textarea> 内容而非非法 value 属性，且收起态无悬空 ARIA ID', () => {
    const store = createDraftStore({
      repoId: 'repo-ssr-body',
      initialSubject: 'feat(ui5): ssr check',
      initialBody: 'SSR body line 1\nSSR body line 2',
    });

    const expandedHtml = render(Composer, {
      props: {
        store,
        snapshot: makeRepoSnapshot({ repoId: 'repo-ssr-body' }),
        defaultBodyExpanded: true,
      },
    }).body;

    // 展开态：<textarea> 不含非法 value="..." 属性，正文作为标准标签体文本输出，且 for/aria-controls 命中存在的 ID
    expect(expandedHtml).toMatch(
      /<textarea\b[^>]*id="composer-body-field"[^>]*>SSR body line 1\nSSR body line 2<\/textarea>/,
    );
    expect(expandedHtml).not.toMatch(/<textarea\b[^>]*\bvalue=/);
    expect(expandedHtml).toContain('for="composer-body-field"');
    expect(expandedHtml).toContain('aria-controls="composer-body-field"');

    // 收起态：卸载 <textarea>，label for 与按钮 aria-controls 均指向真实存在的 #composer-body-collapsed，零悬空 ID
    const collapsedHtml = render(Composer, {
      props: {
        store,
        snapshot: makeRepoSnapshot({ repoId: 'repo-ssr-body' }),
        defaultBodyExpanded: false,
      },
    }).body;
    expect(collapsedHtml).not.toContain('id="composer-body-field"');
    expect(collapsedHtml).not.toContain('for="composer-body-field"');
    expect(collapsedHtml).not.toContain('aria-controls="composer-body-field"');
    expect(collapsedHtml).toContain('id="composer-body-collapsed"');
    expect(collapsedHtml).toContain('for="composer-body-collapsed"');
    expect(collapsedHtml).toContain('aria-controls="composer-body-collapsed"');
    store.dispose();
  });
});

describe('UI-5 · 静态红线、零硬编码样式与 src/app.css 三段主题 / 900px 窄窗 Token 对称性自检', () => {
  it('全部 UI-5 生产文件满足质量红线，且 app.css 中 --wc-* Token 三段对称、窄窗全收敛、零孤儿', () => {
    const ui5StyleComponents = [
      'src/components/working-copy/FileListToolbar.svelte',
      'src/components/working-copy/FileListRow.svelte',
      'src/components/working-copy/FileList.svelte',
      'src/components/working-copy/Composer.svelte',
      'src/components/working-copy/ComposerFormFields.svelte',
      'src/components/working-copy/ComposerAmendBanners.svelte',
      'src/components/working-copy/ComposerDiagnosticsPanel.svelte',
      'src/components/working-copy/AiControls.svelte',
      'src/components/diff-viewer/DiffViewerToolbar.svelte',
    ];
    const ui5LogicFiles = [
      'src/components/working-copy/fileListDirModel.ts',
      'src/components/working-copy/composerInputSync.ts',
      'src/components/diff-viewer/diffBasisModel.ts',
      'src/components/working-copy/fileListModel.ts',
      'src/components/working-copy/fileListTree.ts',
      'src/components/working-copy/fileListActions.ts',
      'src/components/working-copy/fileListViewModel.ts',
      'src/components/working-copy/composerModel.ts',
    ];

    for (const relPath of [...ui5StyleComponents, ...ui5LogicFiles]) {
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

    for (const relPath of ui5StyleComponents) {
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

    const parseWcTokens = (block: string): Map<string, string> => {
      const tokens = new Map<string, string>();
      for (const match of block.matchAll(/(--wc-[a-z0-9-]+)\s*:\s*([^;]+);/gi)) {
        tokens.set(match[1], match[2].trim());
      }
      return tokens;
    };

    const rootBlock = extractRuleBlock(appCss, ':root {');
    const compactBlock = extractRuleBlock(appCss, '@media (max-width: 960px)');
    const systemDarkBlock = extractRuleBlock(appCss, '@media (prefers-color-scheme: dark)');
    const explicitDarkBlock = extractRuleBlock(appCss, ':root[data-theme="dark"]');

    const rootTokens = parseWcTokens(rootBlock);
    const compactTokens = parseWcTokens(compactBlock);
    const systemDarkTokens = parseWcTokens(systemDarkBlock);
    const explicitDarkTokens = parseWcTokens(explicitDarkBlock);

    // 1. 系统深色与显式深色两段中所有 --wc-* 颜色 Token 键值 1:1 完全对称，且浅色 :root 全部具备
    const sysDarkKeys = [...systemDarkTokens.keys()].sort();
    const expDarkKeys = [...explicitDarkTokens.keys()].sort();
    expect(sysDarkKeys.length).toBeGreaterThanOrEqual(20);
    expect(sysDarkKeys).toEqual(expDarkKeys);
    for (const key of sysDarkKeys) {
      expect(systemDarkTokens.get(key), `Dark mismatch for ${key}`).toBe(
        explicitDarkTokens.get(key),
      );
      expect(rootTokens.has(key), `Light :root missing ${key}`).toBe(true);
    }

    // 2. 900px 窄窗收敛全部布局类 --wc-* Token
    const rootLayoutKeys = [...rootTokens.keys()]
      .filter((key) => !systemDarkTokens.has(key))
      .sort();
    const compactKeys = [...compactTokens.keys()].sort();
    expect(compactKeys.length).toBeGreaterThanOrEqual(12);
    expect(compactKeys).toEqual(rootLayoutKeys);

    // 3. 零孤儿 Token：每个在 src/app.css 定义的 --wc-* Token 都在 UI-5 组件源码中被真实消费
    const combinedSource = ui5StyleComponents
      .map((relPath) => fs.readFileSync(path.join(REPO_ROOT, relPath), 'utf8'))
      .join('\n');
    for (const token of rootTokens.keys()) {
      expect(
        combinedSource,
        `Orphan UI-5 CSS token defined in src/app.css but unused: ${token}`,
      ).toContain(token);
    }

    // 4. 窄栏提交底栏防碰撞与表头「暂存」单行对齐约束校验
    const composerFieldsSource = fs.readFileSync(
      path.join(REPO_ROOT, 'src/components/working-copy/ComposerFormFields.svelte'),
      'utf8',
    );
    expect(composerFieldsSource).toContain('flex: 1 1 var(--wc-composer-options-min-width);');
    expect(composerFieldsSource).toContain('white-space: normal;');

    const toolbarSource = fs.readFileSync(
      path.join(REPO_ROOT, 'src/components/working-copy/FileListToolbar.svelte'),
      'utf8',
    );
    expect(toolbarSource).toContain('width: var(--wc-checkbox-col-width);');
    expect(toolbarSource).toContain('white-space: nowrap;');
  });

  it('P1-1：未配置 AI Key 压缩为单行极简条，Composer 固定贴底操作栏且在默认/冲突/分离头高度下保底不裁切', async () => {
    const { default: AiControls } = await import('../../src/components/working-copy/AiControls.svelte');
    const { clampComposerRatio, DEFAULT_COMPOSER_RATIO } = await import(
      '../../src/components/working-copy/workingCopySplitModel'
    );

    const store = createDraftStore({ repoId: 'repo-p11', indexVersion: 1 });
    const snap = makeRepoSnapshot({ repoId: 'repo-p11' });

    // 1. 未配置 AI Key 时进入紧凑单行内联态，保留 unconfigured-hint 与前往 AI 设置按钮
    const unconfiguredAiHtml = render(AiControls, {
      props: {
        store,
        actions: null,
        snapshot: snap,
        aiConfigured: false,
        onOpenAiSettings: () => {},
      },
    }).body;
    expect(unconfiguredAiHtml).toContain('data-ai-compact="true"');
    expect(unconfiguredAiHtml).toContain('ai-controls-bar-compact');
    expect(unconfiguredAiHtml).toContain('data-testid="ai-controls-unconfigured-hint"');
    expect(unconfiguredAiHtml).toContain('data-testid="ai-controls-open-settings-button"');

    // 已配置 AI Key 时退出单行未配置态
    const configuredAiHtml = render(AiControls, {
      props: {
        store,
        actions: null,
        snapshot: snap,
        aiConfigured: true,
      },
    }).body;
    expect(configuredAiHtml).toContain('data-ai-compact="false"');
    expect(configuredAiHtml).not.toContain('data-testid="ai-controls-unconfigured-hint"');

    // 2. Composer 采用上部可滚动草稿区 + 底部固定操作栏，且默认未勾选 --no-verify 时不展开多行说明占高
    const composerHtml = render(Composer, {
      props: { store, snapshot: snap },
    }).body;
    expect(composerHtml).toContain('data-testid="composer-scroll-body"');
    expect(composerHtml).toContain('data-testid="composer-action-dock"');
    expect(composerHtml).toContain('rows="2"');
    expect(composerHtml).not.toContain('data-testid="composer-no-verify-note"');

    // 3. 保留 DEFAULT_COMPOSER_RATIO = 0.28 兼容持久化契约，同时 App 传入 minComposerHeight=216 保底不裁切
    expect(DEFAULT_COMPOSER_RATIO).toBe(0.28);
    const appSrc = fs.readFileSync(path.join(REPO_ROOT, 'src/App.svelte'), 'utf8');
    expect(appSrc).toContain('const WORKING_COPY_MIN_COMPOSER_HEIGHT = 216;');
    expect(appSrc).toContain('minComposerHeight={WORKING_COPY_MIN_COMPOSER_HEIGHT}');

    // 1280×800 默认（split-body ~702px）、分离头（~650px）、合并冲突（~440px）三种高度下，扣除真实 8px 分隔条热区后 Composer 始终 >= 216px 且 FileList >= 120px
    const REAL_SPLITTER_HEIGHT = 8;
    for (const containerHeight of [702, 650, 440]) {
      const clamped = clampComposerRatio(
        DEFAULT_COMPOSER_RATIO,
        containerHeight,
        216,
        120,
        REAL_SPLITTER_HEIGHT,
      );
      const available = containerHeight - REAL_SPLITTER_HEIGHT;
      const composerPx = clamped * available;
      const filesPx = available - composerPx;
      expect(composerPx).toBeGreaterThanOrEqual(215.5);
      expect(filesPx).toBeGreaterThanOrEqual(119.5);
    }

    store.dispose();
  });

  it('P1-01 & P1-02 & P1-03 & P2-02 & P2-R4-04：提交区与 AI 控制区静态 CSS 约束检查（含双轴溢出规范与等效故障样本拦截）及组件 DOM 契约', async () => {
    const appCss = fs.readFileSync(path.join(REPO_ROOT, 'src/app.css'), 'utf8');
    const appSvelteSrc = fs.readFileSync(path.join(REPO_ROOT, 'src/App.svelte'), 'utf8');
    const splitSrc = fs.readFileSync(
      path.join(REPO_ROOT, 'src/components/working-copy/WorkingCopySplit.svelte'),
      'utf8',
    );
    const composerSrc = fs.readFileSync(
      path.join(REPO_ROOT, 'src/components/working-copy/Composer.svelte'),
      'utf8',
    );
    const formFieldsSrc = fs.readFileSync(
      path.join(REPO_ROOT, 'src/components/working-copy/ComposerFormFields.svelte'),
      'utf8',
    );
    const amendBannersSrc = fs.readFileSync(
      path.join(REPO_ROOT, 'src/components/working-copy/ComposerAmendBanners.svelte'),
      'utf8',
    );
    const aiControlsSrc = fs.readFileSync(
      path.join(REPO_ROOT, 'src/components/working-copy/AiControls.svelte'),
      'utf8',
    );
    const { default: AiControls } = await import(
      '../../src/components/working-copy/AiControls.svelte'
    );

    // P2-07：精确提取单个 CSS 规则块（大括号配对截取，绝不跨 `}` 匹配其他规则）
    const extractCssRuleBlock = (source: string, selector: string): string => {
      const styleMatch = /<style[^>]*>([\s\S]*?)<\/style>/.exec(source);
      const css = styleMatch ? styleMatch[1] : source;
      const escaped = selector
        .replace(/[.*+?^${}()|[\]\\]/g, '\\$&')
        .replace(/\s+/g, '\\s+');
      const pattern = new RegExp(`(?:^|[};*/\\s])${escaped}\\s*\\{`, 'g');
      const match = pattern.exec(css);
      expect(match, `未找到 CSS 规则块：${selector}`).not.toBeNull();
      const openBraceIdx = css.indexOf('{', match!.index);
      let depth = 0;
      for (let i = openBraceIdx; i < css.length; i += 1) {
        const ch = css[i];
        if (ch === '{') {
          depth += 1;
        } else if (ch === '}') {
          depth -= 1;
          if (depth === 0) {
            return css.slice(openBraceIdx + 1, i);
          }
        }
      }
      throw new Error(`CSS 规则块大括号未闭合：${selector}`);
    };

    const {
      checkAiControlsStaticCssConstraints,
      checkComposerStaticCssConstraints,
    } = await import('./layout-css-verifier');

    // 1. P1-01 & P2-R4-04 静态 CSS 约束检查：
    //    校验共享辅助面板在 1280px 与 900px 视口均受 >=72px 非零最小高度与限高滚动保护，
    //    表单 .composer-form 具备自身纵轴滚动边界与最小高度，操作栏与提交按钮始终可见可交互
    //    （本项明确定位为静态 CSS 层叠约束检查，不替代真实桌面 WebView 像素排版与点击命中实测）
    expect(composerSrc).toContain('data-testid="composer-aux-panels"');

    const splitComposerSlotRule = extractCssRuleBlock(splitSrc, '.working-copy-composer-slot');
    expect(splitComposerSlotRule).toContain('overflow-y: auto;');
    expect(splitComposerSlotRule).not.toContain('overflow: hidden;');

    const appComposerSlotRule = extractCssRuleBlock(appSvelteSrc, '.composer-slot');
    expect(appComposerSlotRule).toContain('overflow-y: auto;');
    expect(appComposerSlotRule).not.toContain('overflow: hidden;');

    for (const viewportWidth of [1280, 900]) {
      const composerCheck = checkComposerStaticCssConstraints({
        appCss,
        composerSrc,
        formFieldsSrc,
        splitSrc,
        appSvelteSrc,
        viewportWidth,
      });
      expect(composerCheck.violations).toEqual([]);
      expect(composerCheck.passed).toBe(true);
      expect(composerCheck.rootHasVerticalScrollBoundary).toBe(true);
      expect(composerCheck.formHasVerticalScrollBoundary).toBe(true);
      expect(composerCheck.formMinHeightPx).toBeGreaterThanOrEqual(
        viewportWidth <= 960 ? 144 : 148,
      );
      expect(composerCheck.scrollBodyHasVerticalScrollBoundary).toBe(true);
      expect(composerCheck.scrollBodyMinHeightPx).toBeGreaterThanOrEqual(
        viewportWidth <= 960 ? 44 : 48,
      );
      expect(composerCheck.scrollBodyMaxHeightZero).toBe(false);
      expect(composerCheck.actionDockVisible).toBe(true);
      expect(composerCheck.actionDockInteractive).toBe(true);
      expect(composerCheck.actionDockFlexShrink).toBe(0);
      expect(composerCheck.commitButtonVisible).toBe(true);
      expect(composerCheck.commitButtonInteractive).toBe(true);
      expect(composerCheck.auxHasValidHeightConstraint).toBe(true);
      expect(composerCheck.auxMinHeightPx).toBeGreaterThanOrEqual(72);
      expect(composerCheck.auxMaxHeightValid).toBe(true);
      expect(composerCheck.auxMaxHeightZero).toBe(false);
    }

    // P2-06 反向故障样本 1（内存注入）：常规窗口辅助区最大高度改为 none -> 必定失败
    const brokenAuxMaxHeightNoneCss = appCss.replace(
      /--wc-composer-aux-max-height:\s*[^;]+;/,
      '--wc-composer-aux-max-height: none;',
    );
    const brokenAuxMaxHeightNoneCheck = checkComposerStaticCssConstraints({
      appCss: brokenAuxMaxHeightNoneCss,
      composerSrc,
      formFieldsSrc,
      splitSrc,
      appSvelteSrc,
      viewportWidth: 1280,
    });
    expect(brokenAuxMaxHeightNoneCheck.auxMaxHeightRaw).toBe('none');
    expect(brokenAuxMaxHeightNoneCheck.auxMaxHeightValid).toBe(false);
    expect(brokenAuxMaxHeightNoneCheck.auxHasValidHeightConstraint).toBe(false);
    expect(brokenAuxMaxHeightNoneCheck.passed).toBe(false);

    // P2-06 反向故障样本 2（内存注入）：辅助区缺失 max-height 声明 -> 必定失败
    const brokenAuxMissingMaxHeightSrc = composerSrc.replace(
      /(\.composer-aux-panels\s*\{[^}]*?)max-height:\s*[^;]+;/,
      '$1',
    );
    expect(brokenAuxMissingMaxHeightSrc).not.toBe(composerSrc);
    const brokenAuxMissingMaxHeightCheck = checkComposerStaticCssConstraints({
      appCss,
      composerSrc: brokenAuxMissingMaxHeightSrc,
      formFieldsSrc,
      splitSrc,
      appSvelteSrc,
      viewportWidth: 1280,
    });
    expect(brokenAuxMissingMaxHeightCheck.auxMaxHeightRaw).toBeUndefined();
    expect(brokenAuxMissingMaxHeightCheck.auxMaxHeightValid).toBe(false);
    expect(brokenAuxMissingMaxHeightCheck.passed).toBe(false);

    // P2-06 反向故障样本 3（内存注入）：辅助区 max-height: 0（即便 min-height 仍为 72px） -> 必定失败
    const brokenAuxMaxHeightZeroSrc = composerSrc.replace(
      '</style>',
      '\n  .composer-aux-panels { max-height: 0; }\n</style>',
    );
    const brokenAuxMaxHeightZeroCheck = checkComposerStaticCssConstraints({
      appCss,
      composerSrc: brokenAuxMaxHeightZeroSrc,
      formFieldsSrc,
      splitSrc,
      appSvelteSrc,
      viewportWidth: 1280,
    });
    expect(brokenAuxMaxHeightZeroCheck.auxMaxHeightZero).toBe(true);
    expect(brokenAuxMaxHeightZeroCheck.auxMaxHeightValid).toBe(false);
    expect(brokenAuxMaxHeightZeroCheck.passed).toBe(false);

    // P2-06 反向故障样本 4（内存注入）：正文滚动区 .composer-scroll-body 最小高度改为 0（及同时叠加 max-height: 0）-> 必定失败
    const brokenScrollBodyMinZeroSrc = formFieldsSrc.replace(
      '</style>',
      '\n  .composer-scroll-body { min-height: 0; }\n</style>',
    );
    const brokenScrollBodyMinZeroCheck = checkComposerStaticCssConstraints({
      appCss,
      composerSrc,
      formFieldsSrc: brokenScrollBodyMinZeroSrc,
      splitSrc,
      appSvelteSrc,
      viewportWidth: 1280,
    });
    expect(brokenScrollBodyMinZeroCheck.scrollBodyMinHeightPx).toBe(0);
    expect(brokenScrollBodyMinZeroCheck.passed).toBe(false);

    const brokenScrollBodyCollapsedSrc = formFieldsSrc.replace(
      '</style>',
      '\n  .composer-scroll-body { min-height: 0; max-height: 0; }\n</style>',
    );
    const brokenScrollBodyCollapsedCheck = checkComposerStaticCssConstraints({
      appCss: brokenAuxMaxHeightNoneCss,
      composerSrc,
      formFieldsSrc: brokenScrollBodyCollapsedSrc,
      splitSrc,
      appSvelteSrc,
      viewportWidth: 1280,
    });
    expect(brokenScrollBodyCollapsedCheck.scrollBodyMinHeightPx).toBe(0);
    expect(brokenScrollBodyCollapsedCheck.scrollBodyMaxHeightZero).toBe(true);
    expect(brokenScrollBodyCollapsedCheck.auxMaxHeightValid).toBe(false);
    expect(brokenScrollBodyCollapsedCheck.passed).toBe(false);

    // P2-05 扩展故障样本 4（内存注入）：App.svelte 提交区祖先 .composer-slot 设置 display: none -> 必定失败
    const brokenHiddenComposerSlotAppSrc = appSvelteSrc.replace(
      '</style>',
      '\n  .composer-slot { display: none; }\n</style>',
    );
    const brokenHiddenComposerSlotCheck = checkComposerStaticCssConstraints({
      appCss,
      composerSrc,
      formFieldsSrc,
      splitSrc,
      appSvelteSrc: brokenHiddenComposerSlotAppSrc,
      viewportWidth: 1280,
    });
    expect(brokenHiddenComposerSlotCheck.actionDockVisible).toBe(false);
    expect(brokenHiddenComposerSlotCheck.commitButtonVisible).toBe(false);
    expect(brokenHiddenComposerSlotCheck.auxPanelVisible).toBe(false);
    expect(brokenHiddenComposerSlotCheck.passed).toBe(false);

    // 第三轮故障样本 1（内存注入）：900px 窄窗下将辅助区最小/最大高度 Token 均改为 0 -> 必定失败
    const narrowMediaIdx = appCss.indexOf('@media (max-width: 960px)');
    expect(narrowMediaIdx).toBeGreaterThan(0);
    const brokenNarrowAuxCss =
      appCss.slice(0, narrowMediaIdx) +
      appCss
        .slice(narrowMediaIdx)
        .replace(/--wc-composer-aux-min-height:\s*[^;]+;/, '--wc-composer-aux-min-height: 0px;')
        .replace(/--wc-composer-aux-max-height:\s*[^;]+;/, '--wc-composer-aux-max-height: 0px;');
    const brokenNarrowAuxCheck = checkComposerStaticCssConstraints({
      appCss: brokenNarrowAuxCss,
      composerSrc,
      formFieldsSrc,
      viewportWidth: 900,
    });
    expect(brokenNarrowAuxCheck.auxMinHeightPx).toBe(0);
    expect(brokenNarrowAuxCheck.auxMaxHeightZero).toBe(true);
    expect(brokenNarrowAuxCheck.auxHasValidHeightConstraint).toBe(false);
    expect(brokenNarrowAuxCheck.passed).toBe(false);

    // 第四轮等效故障样本 ①（内存注入）：窄窗下通过后代选择器 .composer-root .composer-aux-panels 将最小及最大高度改为 0 -> 必定失败
    const brokenDescendantAuxComposerSrc = composerSrc.replace(
      '</style>',
      '\n  @media (max-width: 960px) { .composer-root .composer-aux-panels { min-height: 0; max-height: 0; } }\n</style>',
    );
    const brokenDescendantAuxCheck = checkComposerStaticCssConstraints({
      appCss,
      composerSrc: brokenDescendantAuxComposerSrc,
      formFieldsSrc,
      viewportWidth: 900,
    });
    expect(brokenDescendantAuxCheck.auxMinHeightPx).toBe(0);
    expect(brokenDescendantAuxCheck.auxMaxHeightZero).toBe(true);
    expect(brokenDescendantAuxCheck.auxHasValidHeightConstraint).toBe(false);
    expect(brokenDescendantAuxCheck.passed).toBe(false);

    // 第四轮等效故障样本 ④（内存注入）：.composer-action-dock 设置 display: none -> 必定失败
    const brokenHiddenDockSrc = formFieldsSrc.replace(
      '</style>',
      '\n  .composer-action-dock { display: none; }\n</style>',
    );
    const brokenHiddenDockCheck = checkComposerStaticCssConstraints({
      appCss,
      composerSrc,
      formFieldsSrc: brokenHiddenDockSrc,
      viewportWidth: 1280,
    });
    expect(brokenHiddenDockCheck.actionDockVisible).toBe(false);
    expect(brokenHiddenDockCheck.commitButtonVisible).toBe(false);
    expect(brokenHiddenDockCheck.passed).toBe(false);

    // 第四轮等效故障样本 ⑤（内存注入）：.composer-action-dock 设置 pointer-events: none -> 必定失败（且沿继承链影响提交按钮）
    const brokenPointerNoneDockSrc = formFieldsSrc.replace(
      '</style>',
      '\n  .composer-action-dock { pointer-events: none; }\n</style>',
    );
    const brokenPointerNoneDockCheck = checkComposerStaticCssConstraints({
      appCss,
      composerSrc,
      formFieldsSrc: brokenPointerNoneDockSrc,
      viewportWidth: 1280,
    });
    expect(brokenPointerNoneDockCheck.actionDockInteractive).toBe(false);
    expect(brokenPointerNoneDockCheck.commitButtonInteractive).toBe(false);
    expect(brokenPointerNoneDockCheck.passed).toBe(false);

    // CSS Overflow Level 3 双轴溢出规范正反向校验（P2-R4-04 / P2-07）：
    // 严格限定在同一 .composer-form { ... } 规则块内替换声明（[^}]*?），绝不跨越右大括号误改后续 .composer-aux-panels 规则
    const originalAuxPanelsBlock = extractCssRuleBlock(composerSrc, '.composer-aux-panels');
    const replaceInComposerFormBlock = (
      src: string,
      prop: 'overflow-x' | 'overflow-y',
      nextValue: string,
    ): string => {
      const pattern = new RegExp(`(\\.composer-form\\s*\\{[^}]*?)${prop}:\\s*[^;]+;`);
      expect(
        pattern.test(src),
        `未在 .composer-form 同一规则块内找到 ${prop} 声明`,
      ).toBe(true);
      return src.replace(pattern, `$1${prop}: ${nextValue};`);
    };

    // 正向：仅把 .composer-form 的 overflow-y 改为 visible 而保留 overflow-x: hidden 时，按 CSS 规范纵轴计算为 auto，绝不误判重叠，亦绝不污染 .composer-aux-panels
    const singleAxisVisibleComposerSrc = replaceInComposerFormBlock(
      composerSrc,
      'overflow-y',
      'visible',
    );
    expect(extractCssRuleBlock(singleAxisVisibleComposerSrc, '.composer-form')).toContain(
      'overflow-y: visible;',
    );
    expect(extractCssRuleBlock(singleAxisVisibleComposerSrc, '.composer-form')).toContain(
      'overflow-x: hidden;',
    );
    expect(extractCssRuleBlock(singleAxisVisibleComposerSrc, '.composer-aux-panels')).toBe(
      originalAuxPanelsBlock,
    );
    const singleAxisCheck = checkComposerStaticCssConstraints({
      appCss,
      composerSrc: singleAxisVisibleComposerSrc,
      formFieldsSrc,
      splitSrc,
      appSvelteSrc,
      viewportWidth: 1280,
    });
    expect(singleAxisCheck.formRawOverflowX).toBe('hidden');
    expect(singleAxisCheck.formRawOverflowY).toBe('visible');
    expect(singleAxisCheck.formComputedOverflowY).toBe('auto');
    expect(singleAxisCheck.formHasVerticalScrollBoundary).toBe(true);
    expect(singleAxisCheck.passed).toBe(true);

    // P2-07 幂等性验证：当 .composer-form 原本已是 overflow-y: visible 时，再次执行块内替换绝不跨块修改 .composer-aux-panels
    const reappliedSingleAxisSrc = replaceInComposerFormBlock(
      singleAxisVisibleComposerSrc,
      'overflow-y',
      'visible',
    );
    expect(extractCssRuleBlock(reappliedSingleAxisSrc, '.composer-aux-panels')).toBe(
      originalAuxPanelsBlock,
    );
    expect(
      checkComposerStaticCssConstraints({
        appCss,
        composerSrc: reappliedSingleAxisSrc,
        formFieldsSrc,
        splitSrc,
        appSvelteSrc,
        viewportWidth: 1280,
      }).passed,
    ).toBe(true);

    // 反向：双轴同时移除滚动/裁剪保护（overflow-x 与 overflow-y 均改为 visible，且最小高降回 120px）-> 必定检出失去纵轴滚动保护
    const dualAxisVisibleComposerSrc = replaceInComposerFormBlock(
      replaceInComposerFormBlock(composerSrc, 'overflow-x', 'visible'),
      'overflow-y',
      'visible',
    );
    expect(extractCssRuleBlock(dualAxisVisibleComposerSrc, '.composer-aux-panels')).toBe(
      originalAuxPanelsBlock,
    );
    const brokenOverlapCss = appCss.replace(
      /--wc-composer-form-min-height:\s*\d+px;/,
      '--wc-composer-form-min-height: 120px;',
    );
    const brokenDualAxisCheck = checkComposerStaticCssConstraints({
      appCss: brokenOverlapCss,
      composerSrc: dualAxisVisibleComposerSrc,
      formFieldsSrc,
      splitSrc,
      appSvelteSrc,
      viewportWidth: 1280,
    });
    expect(brokenDualAxisCheck.formComputedOverflowX).toBe('visible');
    expect(brokenDualAxisCheck.formComputedOverflowY).toBe('visible');
    expect(brokenDualAxisCheck.formHasVerticalScrollBoundary).toBe(false);
    expect(brokenDualAxisCheck.passed).toBe(false);

    // 2. P1-03 & P2-11 & P2-R4-04：AI 控制区静态 CSS 约束检查（外层限高滚动、.ai-hint-row 与 .ai-error-banner 不可隐藏/不可收缩）
    const aiControlsRootRule = extractCssRuleBlock(aiControlsSrc, '.ai-controls');
    for (const viewportWidth of [900, 1280]) {
      const aiCheck = checkAiControlsStaticCssConstraints({
        appCss,
        aiControlsSrc,
        appSvelteSrc,
        viewportWidth,
      });
      expect(aiCheck.violations).toEqual([]);
      expect(aiCheck.passed).toBe(true);
      expect(aiCheck.appSlotHasVerticalScroll).toBe(true);
      expect(aiCheck.aiControlsHasVerticalScroll).toBe(true);
      expect(aiCheck.retryRowVisible).toBe(true);
      expect(aiCheck.retryRowInteractive).toBe(true);
      expect(aiCheck.retryRowFlexShrink).toBe(0);
      expect(aiCheck.retryRowMinHeightPx).toBeGreaterThanOrEqual(22);
      expect(aiCheck.retryButtonVisible).toBe(true);
      expect(aiCheck.retryButtonInteractive).toBe(true);
      expect(aiCheck.errorBannerVisible).toBe(true);
      expect(aiCheck.errorBannerFlexShrink).toBe(0);
      expect(aiCheck.errorBannerMinHeightPx).toBeGreaterThanOrEqual(22);
    }

    // P2-11 反向故障样本（内存注入）：将 .ai-hint-row 退化回可收缩内滚动行 -> 必定失败
    const brokenAiControlsSrc = aiControlsSrc.replace(
      /\.ai-hint-row\s*\{[^}]*\}/,
      '.ai-hint-row { display: flex; flex-wrap: wrap; max-height: 64px; overflow-y: auto; padding: 4px 8px; }',
    );
    const brokenAiCheck = checkAiControlsStaticCssConstraints({
      appCss,
      aiControlsSrc: brokenAiControlsSrc,
      appSvelteSrc,
      viewportWidth: 900,
    });
    expect(brokenAiCheck.retryRowFlexShrink).toBe(1);
    expect(brokenAiCheck.passed).toBe(false);

    // 第四轮等效故障样本 ⑥（内存注入）：.ai-hint-row 设置 display: none -> 必定失败
    const brokenHiddenAiHintRowSrc = aiControlsSrc.replace(
      '</style>',
      '\n  .ai-hint-row { display: none; }\n</style>',
    );
    const brokenHiddenAiHintCheck = checkAiControlsStaticCssConstraints({
      appCss,
      aiControlsSrc: brokenHiddenAiHintRowSrc,
      appSvelteSrc,
      viewportWidth: 900,
    });
    expect(brokenHiddenAiHintCheck.retryRowVisible).toBe(false);
    expect(brokenHiddenAiHintCheck.retryButtonVisible).toBe(false);
    expect(brokenHiddenAiHintCheck.passed).toBe(false);

    // P2-05 扩展故障样本 2（内存注入）：.ai-controls[data-cancel-phase="cancel_failed"] .ai-hint-row { display: none; } -> 必定失败
    const brokenCancelPhaseAttrAiSrc = aiControlsSrc.replace(
      '</style>',
      '\n  .ai-controls[data-cancel-phase="cancel_failed"] .ai-hint-row { display: none; }\n</style>',
    );
    const brokenCancelPhaseAttrCheck = checkAiControlsStaticCssConstraints({
      appCss,
      aiControlsSrc: brokenCancelPhaseAttrAiSrc,
      appSvelteSrc,
      viewportWidth: 900,
    });
    expect(brokenCancelPhaseAttrCheck.retryRowVisible).toBe(false);
    expect(brokenCancelPhaseAttrCheck.retryButtonVisible).toBe(false);
    expect(brokenCancelPhaseAttrCheck.passed).toBe(false);

    // P2-05 扩展故障样本 5（内存注入）：@container wc-ai-controls (max-width: 380px) 内隐藏重试行（同时覆盖 app.css 与组件作用域规则）-> 必定失败
    const brokenContainerHideRetryAppCss = `${appCss}\n@container wc-ai-controls (max-width: 380px) { [data-testid="ai-controls-root"][data-cancel-phase="cancel_failed"] [data-testid="ai-controls-cancel-error"] { display: none; } }\n`;
    const brokenContainerHideRetryCheck = checkAiControlsStaticCssConstraints({
      appCss: brokenContainerHideRetryAppCss,
      aiControlsSrc,
      appSvelteSrc,
      viewportWidth: 900,
    });
    expect(brokenContainerHideRetryCheck.aiContainerWidth).toBeLessThanOrEqual(380);
    expect(brokenContainerHideRetryCheck.retryRowVisible).toBe(false);
    expect(brokenContainerHideRetryCheck.retryButtonVisible).toBe(false);
    expect(brokenContainerHideRetryCheck.passed).toBe(false);

    const brokenContainerHideRetryScopedSrc = aiControlsSrc.replace(
      '</style>',
      '\n  @container wc-ai-controls (max-width: 380px) { .ai-hint-row { display: none; } }\n</style>',
    );
    const brokenContainerHideRetryScopedCheck = checkAiControlsStaticCssConstraints({
      appCss,
      aiControlsSrc: brokenContainerHideRetryScopedSrc,
      appSvelteSrc,
      viewportWidth: 900,
    });
    expect(brokenContainerHideRetryScopedCheck.retryRowVisible).toBe(false);
    expect(brokenContainerHideRetryScopedCheck.retryButtonVisible).toBe(false);
    expect(brokenContainerHideRetryScopedCheck.passed).toBe(false);

    // 3. P1-02 + P2-R4-04：草稿区与展开正文区禁止 Flex 收缩，并用故障样本反向验证绝不跨块虚假匹配
    const brokenFormFieldsSrc = formFieldsSrc.replace(
      /(\.draft-section\s*\{[^}]*?)flex:\s*1 0 auto;/,
      '$1flex: 1 1 auto;',
    );
    const brokenDraftShrinkCheck = checkComposerStaticCssConstraints({
      appCss,
      composerSrc,
      formFieldsSrc: brokenFormFieldsSrc,
      viewportWidth: 1280,
    });
    expect(brokenDraftShrinkCheck.draftSectionFlexShrink).toBe(1);
    expect(brokenDraftShrinkCheck.passed).toBe(false);

    const amendBannerRule = extractCssRuleBlock(amendBannersSrc, '.amend-banner');
    expect(amendBannerRule).toContain('flex-shrink: 0;');

    // 真实渲染验证（P1-01）：同时激活 AI 预览、Hook 诊断、--no-verify 多行说明、可用 Commit 按钮与提交范围提示，均完整共存
    const dualAuxStore = createDraftStore({ repoId: 'repo-dual-aux', indexVersion: 2 });
    const dualSnap = makeRepoSnapshot({ repoId: 'repo-dual-aux', indexVersion: 2 });
    dualAuxStore.setSubject('feat: 验证双辅助面板与 --no-verify 共存');
    dualAuxStore.setNoVerify(true);
    dualAuxStore.appendHookLog('pre-commit: lint 检查失败');
    dualAuxStore.beginAiStream({
      requestId: 'req-dual-aux',
      operationId: 'op-dual-aux',
      repoId: 'repo-dual-aux',
      indexVersion: 2,
      draftRevision: dualAuxStore.draftRevision,
    });
    dualAuxStore.applyStreamFrame({
      kind: 'delta',
      requestId: 'req-dual-aux',
      operationId: 'op-dual-aux',
      seq: 1,
      chunk: 'feat: AI 建议标题\n\n详细说明内容',
    });

    const dualAuxHtml = render(Composer, {
      props: { store: dualAuxStore, snapshot: dualSnap },
    }).body;
    expect(dualAuxHtml).toContain('data-testid="composer-aux-panels"');
    expect(dualAuxHtml).toContain('data-testid="composer-ai-preview"');
    expect(dualAuxHtml).toContain('data-testid="composer-hook-panel"');
    expect(dualAuxHtml).toContain('data-testid="composer-no-verify-note"');
    expect(dualAuxHtml).toContain('data-testid="composer-subject-input"');
    expect(dualAuxHtml).toContain('data-testid="composer-action-dock"');
    expect(dualAuxHtml).toContain('data-testid="composer-commit-button"');
    expect(dualAuxHtml).toContain('data-testid="composer-commit-scope-summary"');
    dualAuxStore.dispose();

    // 真实渲染验证：Amend 已推送上游风险提示 + 仅修改说明提示双提示并存，且均位于 composer-scroll-body 内
    const amendStore = createDraftStore({ repoId: 'repo-amend-dual', indexVersion: 1 });
    const headOid = '1234567890abcdef1234567890abcdef12345678';
    const messageOnlySnap = makeRepoSnapshot({
      repoId: 'repo-amend-dual',
      indexVersion: 1,
      headOid,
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
    });
    amendStore.syncRepoMetadata(messageOnlySnap);
    await amendStore.setAmend(true, {
      baselineLoader: async () => ({
        repoId: 'repo-amend-dual',
        stateVersion: 1,
        indexVersion: 1,
        headOid,
        subject: 'feat: 已推送至上游的旧提交',
        body: '旧正文说明',
        parentOids: ['aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa'],
        isRootCommit: false,
        isMergeCommit: false,
        isPushedToUpstream: true,
        upstreamRef: 'refs/remotes/origin/main',
        canAmendMessageOnly: true,
      }),
    });
    const amendDualHtml = render(Composer, {
      props: { store: amendStore, snapshot: messageOnlySnap },
    }).body;
    expect(amendDualHtml).toContain('data-testid="composer-scroll-body"');
    expect(amendDualHtml).toContain('data-testid="composer-body-input"');
    expect(amendDualHtml).toContain('data-testid="composer-amend-pushed-warning"');
    expect(amendDualHtml).toContain('data-testid="composer-amend-message-only-note"');
    expect(amendDualHtml).toContain('data-testid="composer-action-dock"');
    amendStore.dispose();

    // 4. P2-02：窄提交区容器查询与未配置 AI 下 error / cancelled 终态独立状态行回归，确保「前往 AI 设置」绝不被挤压覆盖
    expect(aiControlsRootRule).toContain('container-type: inline-size;');
    expect(aiControlsRootRule).toContain('container-name: wc-ai-controls;');
    expect(extractCssRuleBlock(aiControlsSrc, '.ai-inline-unconfigured .ai-btn')).toContain(
      'flex-shrink: 0;',
    );
    const aiContainer380 = extractCssRuleBlock(appCss, '@container wc-ai-controls (max-width: 380px)');
    expect(
      extractCssRuleBlock(
        aiContainer380,
        '[data-testid="ai-controls-root"][data-ai-compact="true"] [data-testid="ai-controls-shortcut-hint"]',
      ),
    ).toContain('display: none;');
    const aiContainer300 = extractCssRuleBlock(appCss, '@container wc-ai-controls (max-width: 300px)');
    expect(
      extractCssRuleBlock(
        aiContainer300,
        '[data-testid="ai-controls-root"][data-ai-compact="true"] [data-testid="ai-controls-optional-badge"]',
      ),
    ).toContain('display: none;');

    // 4a. 未配置 AI + error 终态（含超长错误详情）：状态胶囊渲染于独立行，不挤入 ai-controls-bar-compact 横向覆盖「前往 AI 设置」
    const errorUnconfiguredStore = createDraftStore({ repoId: 'repo-ai-err', indexVersion: 1 });
    const aiSnap = makeRepoSnapshot({ repoId: 'repo-ai-err', indexVersion: 1 });
    errorUnconfiguredStore.beginAiStream({
      requestId: 'req-ai-err',
      operationId: 'op-ai-err',
      repoId: 'repo-ai-err',
      indexVersion: 1,
      draftRevision: errorUnconfiguredStore.draftRevision,
    });
    const longErrMsg = `远端 AI 服务返回超长错误详情：${'网络网关超时并伴随上游诊断堆栈信息。'.repeat(24)}`;
    errorUnconfiguredStore.applyStreamFrame({
      kind: 'failed',
      requestId: 'req-ai-err',
      operationId: 'op-ai-err',
      seq: 1,
      error: {
        code: 'Internal',
        message: longErrMsg,
        retryable: true,
        details: null,
      },
    });
    const errorUnconfiguredHtml = render(AiControls, {
      props: {
        store: errorUnconfiguredStore,
        snapshot: aiSnap,
        aiConfigured: false,
        onOpenAiSettings: () => {},
      },
    }).body;
    expect(errorUnconfiguredHtml).toContain('data-ui-state="error"');
    expect(errorUnconfiguredHtml).toContain('data-ai-compact="true"');
    expect(errorUnconfiguredHtml).toContain('data-testid="ai-controls-open-settings-button"');
    expect(errorUnconfiguredHtml).toContain('data-testid="ai-controls-compact-status-row"');
    expect(errorUnconfiguredHtml).toContain('data-testid="ai-controls-error"');
    // 断言紧凑顶部控制条本身不再内嵌 ai-controls-status-badge（已移至独立行）
    const errorBarIdx = errorUnconfiguredHtml.indexOf('ai-controls-bar-compact');
    const errorCompactStatusRowIdx = errorUnconfiguredHtml.indexOf(
      'data-testid="ai-controls-compact-status-row"',
    );
    const errorStatusBadgeIdx = errorUnconfiguredHtml.indexOf(
      'data-testid="ai-controls-status-badge"',
    );
    expect(errorBarIdx).toBeGreaterThanOrEqual(0);
    expect(errorCompactStatusRowIdx).toBeGreaterThan(errorBarIdx);
    expect(errorStatusBadgeIdx).toBeGreaterThan(errorCompactStatusRowIdx);
    errorUnconfiguredStore.dispose();

    // 4b. 未配置 AI + cancelled 终态：状态胶囊同样渲染于独立行，完整保留「前往 AI 设置」
    const cancelledUnconfiguredStore = createDraftStore({ repoId: 'repo-ai-cancel', indexVersion: 1 });
    const cancelSnap = makeRepoSnapshot({ repoId: 'repo-ai-cancel', indexVersion: 1 });
    cancelledUnconfiguredStore.beginAiStream({
      requestId: 'req-ai-cancel',
      operationId: 'op-ai-cancel',
      repoId: 'repo-ai-cancel',
      indexVersion: 1,
      draftRevision: cancelledUnconfiguredStore.draftRevision,
    });
    cancelledUnconfiguredStore.cancelAiStream('user_cancel');
    const cancelledUnconfiguredHtml = render(AiControls, {
      props: {
        store: cancelledUnconfiguredStore,
        snapshot: cancelSnap,
        aiConfigured: false,
        onOpenAiSettings: () => {},
      },
    }).body;
    expect(cancelledUnconfiguredHtml).toContain('data-ui-state="cancelled"');
    expect(cancelledUnconfiguredHtml).toContain('data-ai-compact="true"');
    expect(cancelledUnconfiguredHtml).toContain('data-testid="ai-controls-open-settings-button"');
    expect(cancelledUnconfiguredHtml).toContain('data-testid="ai-controls-compact-status-row"');
    const cancelCompactStatusRowIdx = cancelledUnconfiguredHtml.indexOf(
      'data-testid="ai-controls-compact-status-row"',
    );
    const cancelStatusBadgeIdx = cancelledUnconfiguredHtml.indexOf(
      'data-testid="ai-controls-status-badge"',
    );
    expect(cancelCompactStatusRowIdx).toBeGreaterThan(0);
    expect(cancelStatusBadgeIdx).toBeGreaterThan(cancelCompactStatusRowIdx);
    cancelledUnconfiguredStore.dispose();

    // 4c. P2-11：取消请求被后端拒绝后进入 cancel_failed 状态，按钮栏、独立状态行、取消说明与含「重试取消」按钮的错误行同时渲染且按钮完整可见
    let notifyGenerateDispatched!: () => void;
    const generateDispatchedPromise = new Promise<void>((resolve) => {
      notifyGenerateDispatched = resolve;
    });
    const cancelFailedStore = createDraftStore({
      repoId: 'repo-ai-cancel-fail',
      indexVersion: 1,
      aiTransport: {
        generateCommitMessage: () => {
          notifyGenerateDispatched();
          return new Promise<void>(() => {});
        },
        cancelGeneration: async () => {
          throw {
            code: 'Internal',
            message: '后端拒绝取消请求：通道暂时繁忙',
            retryable: true,
            details: null,
          };
        },
      },
    });
    const cancelFailSnap = makeRepoSnapshot({ repoId: 'repo-ai-cancel-fail', indexVersion: 1 });
    const startHandle = cancelFailedStore.startAiGeneration({
      repoId: 'repo-ai-cancel-fail',
      indexVersion: 1,
    });
    expect(startHandle.started).toBe(true);
    await generateDispatchedPromise;
    const stopRes = await cancelFailedStore.stopAiGeneration('user_cancel');
    expect(stopRes.phase).toBe('cancel_failed');
    const cancelFailedHtml = render(AiControls, {
      props: {
        store: cancelFailedStore,
        snapshot: cancelFailSnap,
        aiConfigured: false,
        onOpenAiSettings: () => {},
      },
    }).body;
    expect(cancelFailedHtml).toContain('data-cancel-phase="cancel_failed"');
    expect(cancelFailedHtml).toContain('data-testid="ai-controls-open-settings-button"');
    expect(cancelFailedHtml).toContain('data-testid="ai-controls-compact-status-row"');
    expect(cancelFailedHtml).toContain('data-testid="ai-controls-cancelled-note"');
    expect(cancelFailedHtml).toContain('data-testid="ai-controls-cancel-error"');
    expect(cancelFailedHtml).toContain('data-testid="ai-controls-retry-cancel-button"');
    expect(cancelFailedHtml).toContain('重试取消');
    cancelFailedStore.dispose();
  });

  it('P2-01 & P2-09：取消拖拽（含异步布局恢复竞态）与无实际位移松手（撞下限/拖回原点/松手回起点）均绝不误改持久化比例', async () => {
    const {
      DEFAULT_MAIN_LAYOUT,
      IPC_COMMANDS,
      setIpcTransportAdapter,
    } = await import('$lib/ipc');
    const { layoutStore } = await import('$stores/layout.svelte');
    const { repoStore } = await import('$stores/repo.svelte');
    const { createNativeLayoutController } = await import(
      '../../src/app/native-layout-controller'
    );
    const { createWorkingCopySplitDragController } = await import(
      '../../src/components/working-copy/workingCopySplitDrag'
    );
    const { clampComposerRatio } = await import(
      '../../src/components/working-copy/workingCopySplitModel'
    );

    const savedLayouts: Array<{ workingCopyComposerRatio: number }> = [];
    const repoId = 'repo-p201-cancel-drag';
    const persistedRatio = 0.28;
    const containerHeight = 500;
    const splitterHeight = 8;
    const minComposerHeight = 216;
    const minFilesHeight = 120;

    // 模拟审查报告复现条件：原始持久化 0.28，但 500px 容器下经 216px 最小高钳位后的渲染比例约为 0.439024
    const renderedEffectiveRatio = clampComposerRatio(
      persistedRatio,
      containerHeight,
      minComposerHeight,
      minFilesHeight,
      splitterHeight,
    );
    expect(renderedEffectiveRatio).toBeCloseTo(216 / 492, 6);

    let pendingLoadResolver: ((value: unknown) => void) | null = null;
    let loadRatioResponse = persistedRatio;
    let deferNextLayoutLoad = false;

    setIpcTransportAdapter({
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        if (command === IPC_COMMANDS.LAYOUT_LOAD) {
          const reqRepoId = args ? Reflect.get(args, 'repoId') : repoId;
          const makeLoaded = () => ({
            ...structuredClone(DEFAULT_MAIN_LAYOUT),
            repoId: typeof reqRepoId === 'string' ? reqRepoId : repoId,
            workingCopyComposerRatio: loadRatioResponse,
          });
          if (deferNextLayoutLoad) {
            deferNextLayoutLoad = false;
            return (await new Promise<unknown>((resolve) => {
              pendingLoadResolver = resolve;
            }).then(() => makeLoaded())) as T;
          }
          return makeLoaded() as T;
        }
        if (command === IPC_COMMANDS.LAYOUT_SAVE) {
          const payload = args ? Reflect.get(args, 'layout') : null;
          if (payload && typeof payload === 'object') {
            const ratioVal = Reflect.get(payload, 'workingCopyComposerRatio');
            if (typeof ratioVal === 'number') {
              savedLayouts.push({ workingCopyComposerRatio: ratioVal });
            }
          }
          return undefined as T;
        }
        throw new Error(`未预期的 IPC 命令：${command}`);
      },
    });

    try {
      repoStore.reset();
      layoutStore.reset();
      const snap = makeRepoSnapshot({ repoId });
      const gen = repoStore.selectRepo(repoId);
      expect(repoStore.applySnapshot(snap, { generation: gen })).toBe(true);
      await layoutStore.loadForRepo(repoId, { selectionEpoch: gen });
      expect(repoStore.activeRepoId).toBe(repoId);
      expect(layoutStore.layout.workingCopyComposerRatio).toBeCloseTo(persistedRatio, 6);
      expect(layoutStore.isDirty).toBe(false);

      const nativeLayout = createNativeLayoutController({
        getWindowBridge: () => null,
        isShellMounted: () => true,
        getWorkspaceColumnsEl: () => null,
        setActiveVerticalSplitter: () => {},
      });

      const listeners = new Map<string, Set<(event: unknown) => void>>();
      const mockWindow = {
        addEventListener(type: string, listener: (event: unknown) => void) {
          let set = listeners.get(type);
          if (!set) {
            set = new Set();
            listeners.set(type, set);
          }
          set.add(listener);
        },
        removeEventListener(type: string, listener: (event: unknown) => void) {
          listeners.get(type)?.delete(listener);
        },
      };
      const emitWindow = (type: string, event: unknown): void => {
        for (const fn of [...(listeners.get(type) ?? [])]) {
          fn(event);
        }
      };

      let previewOverride: number | null = null;
      const cancelCallbacks: Array<{ reason: string; restoredRatio: number | undefined }> = [];
      const dragCtrl = createWorkingCopySplitDragController({
        getCurrentRatio: () =>
          clampComposerRatio(
            previewOverride ?? layoutStore.layout.workingCopyComposerRatio,
            containerHeight,
            minComposerHeight,
            minFilesHeight,
            splitterHeight,
          ),
        getPersistedRatio: () => layoutStore.layout.workingCopyComposerRatio,
        getContainerHeight: () => containerHeight,
        getSplitterHeight: () => splitterHeight,
        getMinComposerHeight: () => minComposerHeight,
        getMinFilesHeight: () => minFilesHeight,
        getScope: () => ({
          repoId: repoStore.activeRepoId,
          selectionGeneration: repoStore.selectionGeneration,
        }),
        getWindowTarget: () => mockWindow,
        onDraggingChange: (dragging) => {
          if (!dragging) {
            previewOverride = null;
          }
        },
        onRatioChange: (nextRatio, session) => {
          previewOverride = nextRatio;
          nativeLayout.handleWorkingCopyRatioChange(nextRatio, session);
        },
        onCommitRatio: (finalRatio, session) => {
          previewOverride = finalRatio;
          nativeLayout.handleWorkingCopyCommitRatio(finalRatio, session);
        },
        onCancelDrag: (reason, session, initialPersistedRatio) => {
          previewOverride = null;
          cancelCallbacks.push({ reason, restoredRatio: initialPersistedRatio });
          nativeLayout.handleWorkingCopyCancelDrag(reason, session, initialPersistedRatio);
        },
      });

      // 1. 按下不移动，依次触发 pointercancel 与 blur -> 严禁篡改 0.28，严禁产生脏标记，flush() 零写入
      expect(dragCtrl.start({ pointerId: 1, clientY: 220, button: 0 })).toBe(true);
      emitWindow('pointercancel', { pointerId: 1, clientY: 220 });
      expect(dragCtrl.start({ pointerId: 2, clientY: 220, button: 0 })).toBe(true);
      emitWindow('blur', {});

      // 2. 按下并拖动位移后按 Escape 取消 -> 同样恢复原始 0.28 且零脏标记、flush() 零写入
      expect(dragCtrl.start({ pointerId: 3, clientY: 220, button: 0 })).toBe(true);
      emitWindow('pointermove', { pointerId: 3, clientY: 270 });
      expect(previewOverride).not.toBeNull();
      expect(previewOverride!).toBeGreaterThan(renderedEffectiveRatio);
      dragCtrl.cancel('escape');

      expect(previewOverride).toBeNull();
      expect(cancelCallbacks).toEqual([
        { reason: 'pointercancel', restoredRatio: persistedRatio },
        { reason: 'blur', restoredRatio: persistedRatio },
        { reason: 'escape', restoredRatio: persistedRatio },
      ]);
      expect(layoutStore.layout.workingCopyComposerRatio).toBeCloseTo(persistedRatio, 6);
      expect(layoutStore.isDirty).toBe(false);
      await layoutStore.flush();
      expect(savedLayouts).toHaveLength(0);

      // 3. P2-09 三种无实际渲染位移松手场景 -> 仅清理预览，严禁误改持久化 0.28
      // 3a. 向上拖动 1px 触碰最小高度下限后松手
      expect(dragCtrl.start({ pointerId: 11, clientY: 220, button: 0 })).toBe(true);
      emitWindow('pointermove', { pointerId: 11, clientY: 219 });
      emitWindow('pointerup', { pointerId: 11, clientY: 219 });
      expect(previewOverride).toBeNull();
      expect(layoutStore.layout.workingCopyComposerRatio).toBeCloseTo(persistedRatio, 6);
      expect(layoutStore.isDirty).toBe(false);

      // 3b. 向下拖远后又拖回原点再松手
      expect(dragCtrl.start({ pointerId: 12, clientY: 220, button: 0 })).toBe(true);
      emitWindow('pointermove', { pointerId: 12, clientY: 270 });
      expect(previewOverride).not.toBeNull();
      emitWindow('pointermove', { pointerId: 12, clientY: 220 });
      emitWindow('pointerup', { pointerId: 12, clientY: 220 });
      expect(previewOverride).toBeNull();
      expect(layoutStore.layout.workingCopyComposerRatio).toBeCloseTo(persistedRatio, 6);
      expect(layoutStore.isDirty).toBe(false);

      // 3c. 最后一次 pointermove 停在 270px，但 pointerup 坐标回到起点 220px
      expect(dragCtrl.start({ pointerId: 13, clientY: 220, button: 0 })).toBe(true);
      emitWindow('pointermove', { pointerId: 13, clientY: 270 });
      expect(previewOverride).toBeGreaterThan(renderedEffectiveRatio);
      emitWindow('pointerup', { pointerId: 13, clientY: 220 });
      expect(previewOverride).toBeNull();
      expect(layoutStore.layout.workingCopyComposerRatio).toBeCloseTo(persistedRatio, 6);
      expect(layoutStore.isDirty).toBe(false);
      await layoutStore.flush();
      expect(savedLayouts).toHaveLength(0);

      // 4. P2-01 异步布局恢复竞态回归：异步加载期间按下分隔条 -> 异步加载恢复 0.50 -> Escape 取消 -> 持久化保持 0.50 且零脏零写入
      const asyncRepoId = 'repo-p201-async-restore';
      const asyncSnap = makeRepoSnapshot({ repoId: asyncRepoId });
      const asyncGen = repoStore.selectRepo(asyncRepoId);
      expect(repoStore.applySnapshot(asyncSnap, { generation: asyncGen })).toBe(true);
      loadRatioResponse = 0.5;
      deferNextLayoutLoad = true;
      const asyncLoadPromise = nativeLayout.loadAndRestoreRepoLayout(asyncRepoId, asyncGen);
      // 此时异步加载尚未返回，layoutStore 仍处于默认 0.28
      expect(layoutStore.layout.workingCopyComposerRatio).toBeCloseTo(0.28, 6);
      expect(dragCtrl.start({ pointerId: 14, clientY: 220, button: 0 })).toBe(true);
      emitWindow('pointermove', { pointerId: 14, clientY: 260 });
      // 放行异步布局恢复 -> 持久化比例更新为 0.50
      expect(pendingLoadResolver).not.toBeNull();
      pendingLoadResolver!(undefined);
      pendingLoadResolver = null;
      await asyncLoadPromise;
      expect(layoutStore.layout.workingCopyComposerRatio).toBeCloseTo(0.5, 6);
      expect(layoutStore.isDirty).toBe(false);
      // 按 Escape 取消拖拽 -> 仅清理本地预览，绝不将刚恢复的 0.50 覆写回 0.28
      dragCtrl.cancel('escape');
      expect(previewOverride).toBeNull();
      expect(layoutStore.layout.workingCopyComposerRatio).toBeCloseTo(0.5, 6);
      expect(layoutStore.isDirty).toBe(false);
      await layoutStore.flush();
      expect(savedLayouts).toHaveLength(0);

      // 5. 正常拖动并松手确认 -> 基于渲染比例平稳增减并正确持久化
      const restoredRenderedRatio = clampComposerRatio(
        0.5,
        containerHeight,
        minComposerHeight,
        minFilesHeight,
        splitterHeight,
      );
      expect(dragCtrl.start({ pointerId: 15, clientY: 220, button: 0 })).toBe(true);
      emitWindow('pointermove', { pointerId: 15, clientY: 269.2 });
      emitWindow('pointerup', { pointerId: 15, clientY: 269.2 });
      await layoutStore.flush();
      expect(savedLayouts).toHaveLength(1);
      expect(savedLayouts[0].workingCopyComposerRatio).toBeCloseTo(
        restoredRenderedRatio + 49.2 / 492,
        4,
      );
      dragCtrl.dispose();
    } finally {
      setIpcTransportAdapter(null);
      layoutStore.reset();
      repoStore.reset();
    }
  });

  it('P2-R4-05：WorkingCopySplit 键盘微调（ArrowUp / Home / ArrowDown / End）触碰上下边界零位移时绝不误写持久化比例', async () => {
    const {
      DEFAULT_MAIN_LAYOUT,
      IPC_COMMANDS,
      setIpcTransportAdapter,
    } = await import('$lib/ipc');
    const { layoutStore } = await import('$stores/layout.svelte');
    const { repoStore } = await import('$stores/repo.svelte');
    const { createNativeLayoutController } = await import(
      '../../src/app/native-layout-controller'
    );
    const {
      compileClientSvelteComponent,
      createInMemorySvelteRenderer,
      flushSync,
      mount,
      unmount,
    } = await import('../ui/a-shared');
    const { clampComposerRatio } = await import(
      '../../src/components/working-copy/workingCopySplitModel'
    );

    const savedLayouts: Array<{ workingCopyComposerRatio: number }> = [];
    let activePersistedRatio = 0.28;
    const repoId = 'repo-p2-r4-05-keyboard-bounds';

    setIpcTransportAdapter({
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        if (command === IPC_COMMANDS.LAYOUT_LOAD) {
          const reqRepoId = args ? Reflect.get(args, 'repoId') : repoId;
          return {
            ...structuredClone(DEFAULT_MAIN_LAYOUT),
            repoId: typeof reqRepoId === 'string' ? reqRepoId : repoId,
            workingCopyComposerRatio: activePersistedRatio,
          } as T;
        }
        if (command === IPC_COMMANDS.LAYOUT_SAVE) {
          const payload = args ? Reflect.get(args, 'layout') : null;
          if (payload && typeof payload === 'object') {
            const ratioVal = Reflect.get(payload, 'workingCopyComposerRatio');
            if (typeof ratioVal === 'number') {
              savedLayouts.push({ workingCopyComposerRatio: ratioVal });
            }
          }
          return undefined as T;
        }
        throw new Error(`未预期的 IPC 命令：${command}`);
      },
    });

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    let mountedSplit: Record<string, unknown> | null = null;

    // 构造与 customRenderer 对齐的空客户端 Snippet（挂载 __renderer 标记以通过 Svelte 5 渲染器校验）
    const makeNoopClientSnippet = () => {
      const fn: unknown = Object.assign(() => {}, { __renderer: host.renderer });
      return fn as import('svelte').Snippet<[]>;
    };

    try {
      const ClientWorkingCopySplit = await compileClientSvelteComponent<
        Record<string, unknown>
      >('src/components/working-copy/WorkingCopySplit.svelte', host.renderer);

      const nativeLayout = createNativeLayoutController({
        getWindowBridge: () => null,
        isShellMounted: () => true,
        getWorkspaceColumnsEl: () => null,
        setActiveVerticalSplitter: () => {},
      });

      const mountWithScenario = async (params: {
        persistedRatio: number;
        containerHeight: number;
        splitterHeight: number;
        minComposerHeight: number;
        minFilesHeight: number;
      }) => {
        if (mountedSplit !== null) {
          await unmount(mountedSplit);
          mountedSplit = null;
        }
        savedLayouts.length = 0;
        activePersistedRatio = params.persistedRatio;
        repoStore.reset();
        layoutStore.reset();
        const snap = makeRepoSnapshot({ repoId });
        const gen = repoStore.selectRepo(repoId);
        expect(repoStore.applySnapshot(snap, { generation: gen })).toBe(true);
        await layoutStore.loadForRepo(repoId, { selectionEpoch: gen });
        expect(layoutStore.layout.workingCopyComposerRatio).toBeCloseTo(
          params.persistedRatio,
          6,
        );

        const root = host.createHostRoot();
        mountedSplit = mount(ClientWorkingCopySplit, {
          target: root,
          renderer: host.renderer,
          props: {
            get ratio() {
              return layoutStore.layout.workingCopyComposerRatio;
            },
            repoId,
            selectionGeneration: gen,
            minComposerHeight: params.minComposerHeight,
            minFilesHeight: params.minFilesHeight,
            files: makeNoopClientSnippet(),
            composer: makeNoopClientSnippet(),
            onRatioChange: nativeLayout.handleWorkingCopyRatioChange,
            onCommitRatio: nativeLayout.handleWorkingCopyCommitRatio,
            onCancelDrag: nativeLayout.handleWorkingCopyCancelDrag,
          },
        });
        flushSync();

        const splitBody = host.findByTestId(root, 'working-copy-split-body');
        const splitter = host.findByTestId(root, 'working-copy-splitter');
        expect(splitBody).not.toBeNull();
        expect(splitter).not.toBeNull();

        splitBody!.clientHeight = params.containerHeight;
        splitter!.clientHeight = params.splitterHeight;
        // 触发一次窗口 resize 同步实测容器与分隔条高度
        host.dispatchWindowEvent('resize', {});
        flushSync();

        return { splitBody: splitBody!, splitter: splitter! };
      };

      const dispatchKey = (
        splitter: { listeners: Map<string, Set<(...args: unknown[]) => unknown>> },
        key: string,
      ): boolean => {
        let prevented = false;
        const handlers = splitter.listeners.get('keydown');
        expect(handlers && handlers.size > 0, '分隔条缺少 keydown 监听器').toBe(true);
        const event = {
          key,
          altKey: false,
          ctrlKey: false,
          metaKey: false,
          shiftKey: false,
          defaultPrevented: false,
          preventDefault() {
            prevented = true;
            this.defaultPrevented = true;
          },
        };
        for (const fn of [...(handlers ?? [])]) {
          fn(event);
        }
        flushSync();
        return prevented;
      };

      // 1. 下限边界复现：容器 500px、分隔条 8px、提交区最小 216px、持久化 0.28、实际渲染 ≈ 0.439024
      //    按 ArrowUp 与 Home 均零位移，必须消费按键但绝不覆盖持久化比例 0.28，且保存请求为 0
      {
        const expectedEffective = clampComposerRatio(0.28, 500, 216, 120, 8);
        expect(expectedEffective).toBeCloseTo(216 / 492, 6);
        const { splitBody, splitter } = await mountWithScenario({
          persistedRatio: 0.28,
          containerHeight: 500,
          splitterHeight: 8,
          minComposerHeight: 216,
          minFilesHeight: 120,
        });

        expect(splitBody.getAttribute('style') ?? '').toContain(
          `--working-copy-composer-ratio: ${expectedEffective}`,
        );

        expect(dispatchKey(splitter, 'ArrowUp')).toBe(true);
        expect(layoutStore.layout.workingCopyComposerRatio).toBeCloseTo(0.28, 6);
        expect(layoutStore.isDirty).toBe(false);
        await layoutStore.flush();
        expect(savedLayouts).toHaveLength(0);

        expect(dispatchKey(splitter, 'Home')).toBe(true);
        expect(layoutStore.layout.workingCopyComposerRatio).toBeCloseTo(0.28, 6);
        expect(layoutStore.isDirty).toBe(false);
        await layoutStore.flush();
        expect(savedLayouts).toHaveLength(0);

        // 反向对照：在同一状态下按 ArrowDown 确实产生正向位移，此时必须更新比例并落盘 1 次
        expect(dispatchKey(splitter, 'ArrowDown')).toBe(true);
        await layoutStore.flush();
        expect(savedLayouts).toHaveLength(1);
        expect(layoutStore.layout.workingCopyComposerRatio).toBeCloseTo(
          expectedEffective + 0.02,
          6,
        );
        expect(savedLayouts[0].workingCopyComposerRatio).toBeCloseTo(
          expectedEffective + 0.02,
          6,
        );
      }

      // 2. 上限边界复现：容器 400px、分隔条 8px、文件区最小 120px（上限 ≈ 0.693878）、持久化 0.74
      //    按 ArrowDown 与 End 均零位移，必须消费按键但绝不覆盖持久化比例 0.74，且保存请求为 0
      {
        const expectedUpperEffective = clampComposerRatio(0.74, 400, 216, 120, 8);
        expect(expectedUpperEffective).toBeCloseTo(1 - 120 / 392, 6);
        const { splitter } = await mountWithScenario({
          persistedRatio: 0.74,
          containerHeight: 400,
          splitterHeight: 8,
          minComposerHeight: 216,
          minFilesHeight: 120,
        });

        expect(dispatchKey(splitter, 'ArrowDown')).toBe(true);
        expect(layoutStore.layout.workingCopyComposerRatio).toBeCloseTo(0.74, 6);
        expect(layoutStore.isDirty).toBe(false);
        await layoutStore.flush();
        expect(savedLayouts).toHaveLength(0);

        expect(dispatchKey(splitter, 'End')).toBe(true);
        expect(layoutStore.layout.workingCopyComposerRatio).toBeCloseTo(0.74, 6);
        expect(layoutStore.isDirty).toBe(false);
        await layoutStore.flush();
        expect(savedLayouts).toHaveLength(0);

        // 静态上限（0.75）下按 ArrowDown / End 同样零写入
        const { splitter: staticMaxSplitter } = await mountWithScenario({
          persistedRatio: 0.75,
          containerHeight: 600,
          splitterHeight: 8,
          minComposerHeight: 216,
          minFilesHeight: 120,
        });
        expect(dispatchKey(staticMaxSplitter, 'ArrowDown')).toBe(true);
        expect(dispatchKey(staticMaxSplitter, 'End')).toBe(true);
        expect(layoutStore.layout.workingCopyComposerRatio).toBeCloseTo(0.75, 6);
        expect(layoutStore.isDirty).toBe(false);
        await layoutStore.flush();
        expect(savedLayouts).toHaveLength(0);
      }
    } finally {
      if (mountedSplit !== null) {
        await unmount(mountedSplit);
      }
      restoreGlobals();
      setIpcTransportAdapter(null);
      layoutStore.reset();
      repoStore.reset();
    }
  });
});
