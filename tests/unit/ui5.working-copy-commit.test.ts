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
});
