// M1.1 真机异常与界面细节 6 项优化及第二轮审查修复定向单元测试：
// - b06（含 P2-03）：D0 隔离模式置灰「前台交互认证」、自动切非交互并提示；冷启动 bootstrap 未返回前锁定认证选择与提交；旧版缺字段兼容非隔离；
// - UI-1（P2-06）：1280px 常规短仓库名（repo-main）完整容纳，且摘要内部最小宽度预算与外层一致（超长仓名可省略防溢出）；
// - UI-2：SettingsDrawer 抽屉高度上限放宽至 75%，小窗口仍保留 settings-drawer-body 内部滚动；
// - UI-3（P2-07）：单徽章受组宽 100% 共同约束先自身省略并保留 title 全名；多徽章空间不足时保留完整可见项 + 不可收缩 `+N` 入口可读全部其余引用全名；
// - UI-4（P1-02 / P2-08）：非快进拒推清除同仓旧同步通知（成功→拒推、失败→拒推、Pull 成功→再次拒推）而不误清非同步业务通知；拒推叠加 refreshFailed 时在黄色横幅合并展示刷新失败告警。

import fs from 'node:fs';
import path from 'node:path';
import { render } from 'svelte/server';
import { afterEach, describe, expect, it } from 'vitest';
import {
  IPC_COMMANDS,
  setIpcTransportAdapter,
  type CommandError,
  type IpcChannelLike,
  type RepoSnapshot,
} from '$lib/ipc';
import type {
  CloneRepoRequest,
  CloneRepoResponse,
  CloneStreamFrame,
  RefTreeSnapshot,
  SyncOperationResponse,
} from '$lib/ipc_m11';
import { repoStore } from '$stores/repo.svelte';
import { createRepoOperationState } from '../../src/app/repo-operation-state.svelte';
import { createSyncOperations } from '../../src/app/sync-operations';
import { createShellViewState } from '../../src/app/shell-view-state.svelte';
import type { ShellNoticeInput } from '../../src/app/branch-operation-feedback';
import { createActivityController } from '../../src/components/toolbar/Activity.controller';
import CloneDialog from '../../src/components/bookmarks/CloneDialog.svelte';
import { createCloneDialogController } from '../../src/components/bookmarks/CloneDialog.controller';
import { formatCloneError } from '../../src/components/bookmarks/CloneDialog.logic';
import ToolbarRepoSummary from '../../src/components/toolbar/ToolbarRepoSummary.svelte';
import { buildToolbarRepoSummary } from '../../src/components/toolbar/Toolbar.types';
import PushStatusFeedback from '../../src/components/toolbar/PushStatusFeedback.svelte';
import { derivePushViewState } from '../../src/components/toolbar/Push.viewState';
import CommitListRow from '../../src/components/commit-list/CommitListRow.svelte';
import {
  parseCommitRefBadges,
  partitionCommitRefBadges,
  resolveCommitRefBadgeGroupBudgetPx,
} from '../../src/components/commit-list/commit-list-refs';
import SettingsDrawer from '../../src/app/SettingsDrawer.svelte';
import { createSettingsStore } from '../../src/stores/settings.svelte';
import {
  createStaticStyleEngine,
  findStaticNodeByClass,
  findStaticNodeByTestId,
  parseCssPercent,
  parseCssPx,
  parseSsrHtmlToStaticDomTree,
  readComputedFlexShrink,
  resolveComputedOverflow,
} from './css-static-cascade';
import { checkToolbarStaticCssConstraints } from './layout-css-verifier';

const REPO_ROOT = path.resolve(import.meta.dirname, '../..');

function makeRepoSnapshot(overrides: Partial<RepoSnapshot> = {}): RepoSnapshot {
  return {
    repoId: 'repo-opt-unit',
    worktreePath: '/tmp/repo-main',
    gitDirPath: '/tmp/repo-main/.git',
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

function makeRefs(repoId: string, stateVersion = 5): RefTreeSnapshot {
  return {
    repoId,
    stateVersion,
    headRef: 'refs/heads/main',
    headOid: 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa',
    dirty: false,
    lastFetchTimestampMs: null,
    localBranches: [
      {
        fullName: 'refs/heads/main',
        shortName: 'main',
        kind: 'LocalBranch',
        targetOid: 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa',
        isHead: true,
        upstreamFullName: 'refs/remotes/origin/main',
        aheadBehind: { ahead: 1, behind: 1, diverged: true },
        remoteName: 'origin',
      },
    ],
    remoteBranches: [],
    tags: [],
  };
}

afterEach(() => {
  setIpcTransportAdapter(null);
  repoStore.reset();
});

describe('M1.1 真机异常与界面细节 6 项优化及第二轮审查修复单元测试', () => {
  it('b06 与 P2-03：隔离模式置灰前台认证、冷启动未就绪锁定选择与提交、非隔离保持现状', async () => {
    // 1. 冷启动 bootstrap 尚未返回（isolationStatePending: true）：禁用认证下拉与提交按钮，展示等待提示
    const pendingHtml = render(CloneDialog, {
      props: {
        open: true,
        folderId: null,
        suggestedTargetPath: '/tmp/clones',
        isolatedMode: false,
        isolationStatePending: true,
        onClose: () => {},
        onCloned: () => {},
      },
    }).body;
    expect(pendingHtml).toContain('data-testid="clone-isolation-pending-hint"');
    expect(pendingHtml).toMatch(
      /<select\b[^>]*data-testid="clone-auth-mode-select"[^>]*\bdisabled\b[^>]*>/,
    );
    expect(pendingHtml).toMatch(
      /<button\b[^>]*data-testid="clone-submit-btn"[^>]*\bdisabled\b[^>]*>/,
    );

    // 2. 隔离模式 SSR 渲染：option[value="foregroundInteractive"] 置灰，提示文案精准匹配，默认选中 nonInteractive
    const isolatedHtml = render(CloneDialog, {
      props: {
        open: true,
        folderId: null,
        suggestedTargetPath: '/tmp/clones',
        isolatedMode: true,
        isolationStatePending: false,
        onClose: () => {},
        onCloned: () => {},
      },
    }).body;
    expect(isolatedHtml).toContain('data-testid="clone-isolated-auth-hint"');
    expect(isolatedHtml).toContain(
      '隔离验收环境已禁用交互认证，已自动使用非交互模式',
    );
    expect(isolatedHtml).toMatch(
      /<option\b[^>]*value="foregroundInteractive"[^>]*\bdisabled\b[^>]*>/,
    );
    expect(isolatedHtml).toMatch(
      /<option\b[^>]*value="nonInteractive"[^>]*\bselected\b[^>]*>/,
    );

    // 3. 非隔离模式 SSR 渲染：保持默认前台交互认证、不禁用选项、不渲染隔离提示
    const normalHtml = render(CloneDialog, {
      props: {
        open: true,
        folderId: null,
        suggestedTargetPath: '/tmp/clones',
        isolatedMode: false,
        isolationStatePending: false,
        onClose: () => {},
        onCloned: () => {},
      },
    }).body;
    expect(normalHtml).not.toContain('data-testid="clone-isolated-auth-hint"');
    expect(normalHtml).not.toContain('data-testid="clone-isolation-pending-hint"');
    expect(normalHtml).not.toMatch(
      /<option\b[^>]*value="foregroundInteractive"[^>]*\bdisabled\b[^>]*>/,
    );
    expect(normalHtml).toMatch(
      /<option\b[^>]*value="foregroundInteractive"[^>]*\bselected\b[^>]*>/,
    );

    // 4. 控制器逻辑：isolationStatePending 期间拦截 setAuthMode 与 submitClone，就绪并确认隔离后仅允许 nonInteractive
    const submittedRequests: CloneRepoRequest[] = [];
    let isIsolated = false;
    let isPending = true;
    const controller = createCloneDialogController({
      initialSuggestedTargetPath: '/tmp/clones',
      initialFolderId: null,
      isOpen: () => true,
      getIsolatedMode: () => isIsolated,
      getIsolationStatePending: () => isPending,
      getSuggestedTargetPath: () => '/tmp/clones',
      getCloneRepo: () => async (req: CloneRepoRequest, _ch: IpcChannelLike<CloneStreamFrame>): Promise<CloneRepoResponse> => {
        submittedRequests.push(req);
        return {
          operationId: req.operationId,
          terminalKind: 'completed',
          repoId: 'repo-cloned-iso',
          worktreePath: req.targetPath,
          cleanupStatus: 'NotNeeded',
          retainedTempPath: null,
        };
      },
      getCancelClone: () => undefined,
      getCreateChannel: () => (opId, _onFrame) => ({
        isDisposed: false,
        isCancelled: false,
        rawChannel: { opId },
        cancel() {},
        dispose() {},
        close() {},
      }),
      getGenerateOperationId: () => () => 'op-clone-iso-unit-1',
      getCheckTargetPath: () => undefined,
      onCloned: () => {},
    });

    controller.setRemoteUrl('https://example.com/org/demo.git');
    // 冷启动等待期间尝试切认证模式或提交必须被拦截，绝不提前发出请求
    controller.setAuthMode('nonInteractive');
    expect(controller.getState().authMode).toBe('foregroundInteractive');
    await controller.submitClone();
    expect(submittedRequests).toHaveLength(0);

    // bootstrap 返回隔离模式后解锁，自动切换为 nonInteractive 并拒绝切回 foregroundInteractive
    isPending = false;
    isIsolated = true;
    controller.setIsolatedMode(true);
    expect(controller.getState().authMode).toBe('nonInteractive');

    controller.setAuthMode('foregroundInteractive');
    expect(controller.getState().authMode).toBe('nonInteractive');

    await controller.submitClone();
    expect(submittedRequests).toHaveLength(1);
    expect(submittedRequests[0].authMode).toBe('nonInteractive');

    // 5. 前台交互认证中文指引与凭据脱敏格式化验证
    const fgGuidanceError: CommandError = {
      code: 'AuthFailed',
      message:
        '当前克隆需要远端认证，但图形界面无交互终端且未检测到可用的系统 Askpass 或已保存凭据，无法读取用户名或密码。请配置系统 Askpass / Git Credential Helper（如 macOS 钥匙串或 Git Credential Manager），或在终端提前保存该远端凭据后再试。\n原始诊断（已脱敏）：fatal: could not read Username for \'https://alice:secret_tok_abc@example.com/org/repo.git\': terminal prompts disabled',
      retryable: true,
      details: null,
    };
    const formatted = formatCloneError(fgGuidanceError);
    expect(formatted).toContain('[AuthFailed]');
    expect(formatted).toContain('系统 Askpass');
    expect(formatted).toContain('Git Credential Helper');
    expect(formatted).not.toContain('secret_tok_abc');
    expect(formatted).toContain('https://***@example.com/org/repo.git');
  });

  it('UI-1 与 P2-06：1280px 常规短仓名完整容纳，且摘要最小宽预算与可收缩策略一致（超长仓名组合不溢出）', () => {
    const appCss = fs.readFileSync(path.join(REPO_ROOT, 'src/app.css'), 'utf8');
    const toolbarSrc = fs.readFileSync(
      path.join(REPO_ROOT, 'src/components/toolbar/Toolbar.svelte'),
      'utf8',
    );
    const repoSummarySrc = fs.readFileSync(
      path.join(REPO_ROOT, 'src/components/toolbar/ToolbarRepoSummary.svelte'),
      'utf8',
    );
    const actionGroupSrc = fs.readFileSync(
      path.join(REPO_ROOT, 'src/components/toolbar/ToolbarActionGroup.svelte'),
      'utf8',
    );
    const pullSplitSrc = fs.readFileSync(
      path.join(REPO_ROOT, 'src/components/toolbar/SyncPullSplitButton.svelte'),
      'utf8',
    );
    const pushSrc = fs.readFileSync(
      path.join(REPO_ROOT, 'src/components/toolbar/Push.svelte'),
      'utf8',
    );
    const activityToggleSrc = fs.readFileSync(
      path.join(REPO_ROOT, 'src/components/toolbar/ToolbarActivityToggle.svelte'),
      'utf8',
    );

    // 1. 常规短仓库名（repo-main）与超长仓库名组合同时验证
    const ultraLongRepoSnap = makeRepoSnapshot({
      worktreePath:
        '/tmp/enterprise-monorepo-super-long-repository-name-for-1280px-budget-check',
      headBranch: 'feature/team-platform/very-long-branch-name-2026',
    });
    const summaryHtml = render(ToolbarRepoSummary, {
      props: {
        repoSummary: buildToolbarRepoSummary(ultraLongRepoSnap),
        onTriggerQuickSwitch: () => {},
        quickSwitchShortcutLabel: 'Cmd+Shift+O',
      },
    }).body;
    const root = { tag: 'html', children: [] };
    parseSsrHtmlToStaticDomTree(summaryHtml, {
      parent: root,
      defaultScope: 'ToolbarRepoSummary',
    });

    const engine1280 = createStaticStyleEngine(
      [
        { source: appCss },
        { source: repoSummarySrc, componentScope: 'ToolbarRepoSummary' },
      ],
      { viewportWidth: 1280, colorScheme: 'light' },
    );
    const engine900 = createStaticStyleEngine(
      [
        { source: appCss },
        { source: repoSummarySrc, componentScope: 'ToolbarRepoSummary' },
      ],
      { viewportWidth: 900, colorScheme: 'light' },
    );

    const summaryNode = findStaticNodeByTestId(root, 'toolbar-repo-summary')!;
    const switcherNode = findStaticNodeByTestId(root, 'toolbar-repo-switcher')!;
    const nameNode = findStaticNodeByTestId(root, 'toolbar-repo-name')!;
    const headNode = findStaticNodeByTestId(root, 'toolbar-head-badge')!;

    const summaryStyle1280 = engine1280.computeStyle(summaryNode);
    const switcherStyle1280 = engine1280.computeStyle(switcherNode);
    const nameStyle1280 = engine1280.computeStyle(nameNode);
    const headStyle1280 = engine1280.computeStyle(headNode);

    // .repo-identity 恢复可收缩（flex-shrink: 1），且 .repo-head-badge 收缩权重更高（flex-shrink: 2）优先让步
    expect(readComputedFlexShrink(switcherStyle1280)).toBe(1);
    expect(readComputedFlexShrink(headStyle1280)).toBeGreaterThan(
      readComputedFlexShrink(switcherStyle1280),
    );
    expect(nameStyle1280.get('text-overflow')).toBe('ellipsis');
    expect(nameStyle1280.get('overflow')).toBe('hidden');
    expect(parseCssPx(nameStyle1280.get('min-width'))).toBe(0);

    // 1280px 宽松/常规态下 max-width >= 148px，足以完整容纳 repo-main（约 114px）
    const repoMaxWidth1280 = parseCssPx(
      switcherStyle1280.variables.get('--toolbar-repo-max-width'),
    )!;
    const repoMinWidth1280 = parseCssPx(
      switcherStyle1280.variables.get('--toolbar-repo-min-width'),
    )!;
    const headMinWidth1280 = parseCssPx(
      headStyle1280.variables.get('--toolbar-head-min-width'),
    )!;
    const groupGap1280 = parseCssPx(
      summaryStyle1280.variables.get('--toolbar-group-gap'),
    )!;
    const summaryMinWidth1280 = parseCssPx(
      summaryStyle1280.variables.get('--toolbar-summary-min-width'),
    )!;

    expect(repoMaxWidth1280).toBeGreaterThanOrEqual(148);
    expect(repoMaxWidth1280 - 48).toBeGreaterThan(66);

    // P2-06 核心预算自洽断言：内部两项最小宽 + 间距严格 <= 外层 --toolbar-summary-min-width，
    // 即使遇到超长仓库名组合，实际最小宽仍为 184px（绝不膨胀到 260px 推超 1264px 可用宽度）
    const actualSummaryMinWidth1280 =
      repoMinWidth1280 + groupGap1280 + headMinWidth1280;
    expect(actualSummaryMinWidth1280).toBeLessThanOrEqual(summaryMinWidth1280);
    const toolbarPadX1280 =
      parseCssPx(summaryStyle1280.variables.get('--toolbar-pad-x')) ?? 8;
    const toolbarGap1280 =
      parseCssPx(summaryStyle1280.variables.get('--toolbar-gap')) ?? 4;
    const availableWidth1280 = 1280 - toolbarPadX1280 * 2;
    const fullRowMinBudgetWithUltraLongRepo =
      actualSummaryMinWidth1280 +
      1 +
      226 +
      72 +
      1 +
      58 +
      79 +
      1 +
      132 +
      270 +
      46 +
      114 +
      toolbarGap1280 * 12;
    expect(fullRowMinBudgetWithUltraLongRepo).toBeLessThan(availableWidth1280);

    // 900px 窄窗下同样满足内部最小宽之和 <= 外层 summary 最小宽
    const summaryStyle900 = engine900.computeStyle(summaryNode);
    const repoMinWidth900 = parseCssPx(
      summaryStyle900.variables.get('--toolbar-repo-min-width'),
    )!;
    const headMinWidth900 = parseCssPx(
      summaryStyle900.variables.get('--toolbar-head-min-width'),
    )!;
    const groupGap900 = parseCssPx(
      summaryStyle900.variables.get('--toolbar-group-gap'),
    )!;
    const summaryMinWidth900 = parseCssPx(
      summaryStyle900.variables.get('--toolbar-summary-min-width'),
    )!;
    expect(repoMinWidth900 + groupGap900 + headMinWidth900).toBeLessThanOrEqual(
      summaryMinWidth900,
    );

    // 主工具栏 1280px / 900px 既有静态 CSS 约束继续零违规通过
    expect(
      checkToolbarStaticCssConstraints({
        appCss,
        toolbarSrc,
        repoSummarySrc,
        actionGroupSrc,
        pullSplitSrc,
        pushSrc,
        activityToggleSrc,
        viewportWidth: 1280,
      }).passed,
    ).toBe(true);
    expect(
      checkToolbarStaticCssConstraints({
        appCss,
        toolbarSrc,
        repoSummarySrc,
        actionGroupSrc,
        pullSplitSrc,
        pushSrc,
        activityToggleSrc,
        viewportWidth: 900,
      }).passed,
    ).toBe(true);
  });

  it('UI-2：SettingsDrawer 抽屉高度上限放宽至 75% 且小窗口保留内部滚动', () => {
    const appCss = fs.readFileSync(path.join(REPO_ROOT, 'src/app.css'), 'utf8');
    const drawerSrc = fs.readFileSync(
      path.join(REPO_ROOT, 'src/app/SettingsDrawer.svelte'),
      'utf8',
    );
    const settingsStore = createSettingsStore();
    const drawerHtml = render(SettingsDrawer, {
      props: {
        settingsTab: 'identity',
        repoIdentitySaving: false,
        aiRecoveryBlocked: false,
        aiConfigState: {
          latestConfigVersion: 0,
          authoritativeWatermark: 0,
          authoritativeActiveVersion: null,
          confirmedConfigVersion: 0,
          confirmedBaseUrl: null,
          confirmedModel: null,
          bootstrapped: true,
          syncInFlight: false,
          syncError: null,
          recoveryBlocked: false,
          recoveryBlockReason: null,
          endpointBindingRequired: false,
          configConfirmed: false,
        },
        settingsStore,
        repoId: 'repo-opt-unit',
        activeRepoLabel: 'repo-main',
        onSelectTab: () => {},
        onRequestClose: () => {},
        onNotice: () => {},
        onAiSaved: () => {},
        onAiReset: () => {},
        onApiKeyChange: () => {},
        onIdentitySaved: () => {},
        onIdentityRecover: async () => {},
        onIdentitySavingChange: () => {},
      },
    }).body;

    const root = { tag: 'html', children: [] };
    parseSsrHtmlToStaticDomTree(drawerHtml, {
      parent: root,
      defaultScope: 'SettingsDrawer',
    });
    const engine = createStaticStyleEngine(
      [
        { source: appCss },
        { source: drawerSrc, componentScope: 'SettingsDrawer' },
      ],
      { viewportWidth: 900, colorScheme: 'light' },
    );

    const drawerNode = findStaticNodeByTestId(root, 'settings-drawer')!;
    const headerNode = findStaticNodeByClass(root, 'settings-drawer-header')!;
    const bodyNode = findStaticNodeByClass(root, 'settings-drawer-body')!;

    const drawerStyle = engine.computeStyle(drawerNode);
    const headerStyle = engine.computeStyle(headerNode);
    const bodyStyle = engine.computeStyle(bodyNode);

    const maxHeightPct = parseCssPercent(drawerStyle.get('max-height'));
    expect(maxHeightPct).toBeCloseTo(0.75, 4);
    expect(readComputedFlexShrink(headerStyle)).toBe(0);
    expect(parseCssPx(bodyStyle.get('min-height'))).toBe(0);
    const bodyOverflow = resolveComputedOverflow(bodyStyle);
    expect(bodyOverflow.computedY).toBe('auto');
  });

  it('UI-3 与 P2-07：单徽章受组宽 100% 限制先自身省略，多徽章空间不足时折叠为可见项 + 不可收缩 +N 且可读其余全名', () => {
    const appCss = fs.readFileSync(path.join(REPO_ROOT, 'src/app.css'), 'utf8');
    const rowSrc = fs.readFileSync(
      path.join(REPO_ROOT, 'src/components/commit-list/CommitListRow.svelte'),
      'utf8',
    );
    const longTag = 'v1.0.0-release-candidate.2026';
    const extraBranchA = 'feature/platform/super-long-release-tracking-alpha';
    const extraBranchB = 'origin/release/2026-q4-hotfix';

    // 1. 纯逻辑分区验证：280px 极窄中栏下多枚徽章必须收敛为完整可见项 + `+N` 且 `overflowTitle` 含所有隐藏引用全名
    const parsedMany = parseCommitRefBadges(
      ['HEAD -> main', 'origin/main', `tag: ${longTag}`, extraBranchA, extraBranchB],
      { isHead: true, refs: makeRefs('repo-opt-unit') },
    );
    const narrowBudget = resolveCommitRefBadgeGroupBudgetPx({
      availableRowWidthPx: 280,
      graphColumnWidthPx: 40,
      hasKindTag: false,
    });
    const narrowPartition = partitionCommitRefBadges(parsedMany, {
      availableGroupWidthPx: narrowBudget.groupBudgetPx,
      maxBadgeWidthPx: narrowBudget.maxBadgeWidthPx,
    });
    expect(narrowPartition.visible.length).toBeGreaterThanOrEqual(1);
    expect(narrowPartition.hidden.length).toBeGreaterThanOrEqual(2);
    expect(narrowPartition.overflowTitle).not.toBeNull();
    for (const hiddenBadge of narrowPartition.hidden) {
      expect(narrowPartition.overflowTitle!).toContain(hiddenBadge.raw);
    }

    // 2. 窄中栏渲染 CommitListRow（availableRowWidth = 280）：验证 `+N` 入口渲染、不可收缩且保留全部隐藏引用 title
    const narrowRowHtml = render(CommitListRow, {
      props: {
        entry: {
          oid: '1111111111111111111111111111111111111111',
          shortOid: '1111111',
          parentOids: ['0000000000000000000000000000000000000000'],
          subject: 'feat: commit subject must remain readable in 280px middle pane',
          authorName: 'Kurisu',
          authorEmail: 'kurisu@example.invalid',
          authorTimestampSec: 1735300000,
          committerTimestampSec: 1735300000,
          isHead: true,
          isMerge: false,
          isRoot: false,
          refBadges: [
            'HEAD -> main',
            'origin/main',
            `tag: ${longTag}`,
            extraBranchA,
            extraBranchB,
          ],
        },
        virtualIndex: 0,
        top: 0,
        size: 52,
        activeSelectedOid: null,
        refs: makeRefs('repo-opt-unit'),
        availableRowWidth: 280,
        onMouseDown: () => {},
        onActivate: () => {},
        onListKeyDown: () => {},
      },
    }).body;

    expect(narrowRowHtml).toContain('data-testid="commit-ref-overflow-badge"');
    expect(narrowRowHtml).toContain(extraBranchA);
    expect(narrowRowHtml).toContain(extraBranchB);
    expect(narrowRowHtml).toContain(`tag: ${longTag}`);

    const root = { tag: 'html', children: [] };
    parseSsrHtmlToStaticDomTree(narrowRowHtml, {
      parent: root,
      defaultScope: 'CommitListRow',
    });
    const engine1280 = createStaticStyleEngine(
      [
        { source: appCss },
        { source: rowSrc, componentScope: 'CommitListRow' },
      ],
      { viewportWidth: 1280, colorScheme: 'light' },
    );

    const groupNode = findStaticNodeByTestId(root, 'commit-ref-badges')!;
    const badgeNode = findStaticNodeByTestId(root, 'commit-ref-badge')!;
    const overflowNode = findStaticNodeByTestId(root, 'commit-ref-overflow-badge')!;
    const subjectNode = findStaticNodeByTestId(root, 'commit-row-subject')!;

    const groupStyle = engine1280.computeStyle(groupNode);
    const badgeStyle = engine1280.computeStyle(badgeNode);
    const overflowStyle = engine1280.computeStyle(overflowNode);
    const subjectStyle = engine1280.computeStyle(subjectNode);

    const groupMaxPct = parseCssPercent(
      groupStyle.variables.get('--commit-ref-group-max-width'),
    )!;
    expect(groupMaxPct).toBeGreaterThanOrEqual(0.55);
    expect(groupMaxPct).toBeLessThanOrEqual(0.65);
    // P2-05：CSS 规则与内联样式真正将计算出的 groupBudgetPx 绑定到 .ref-badge-group 的 max-width（单泳道 26px 图列下为 128px，标题保留 96px）
    expect(groupStyle.get('max-width')).toContain('min(');
    expect(groupStyle.get('max-width')).toContain('58%');
    const renderedBudgetPx = Number(groupNode.attributes?.['data-group-budget-px']);
    expect(renderedBudgetPx).toBe(128);
    const groupInlineStyle = groupNode.attributes?.style ?? '';
    expect(groupInlineStyle).toContain(
      `--commit-ref-group-budget-px: ${renderedBudgetPx}px`,
    );
    expect(groupInlineStyle).toContain(
      `max-width: min(var(--commit-ref-group-max-width), ${renderedBudgetPx}px)`,
    );

    // 单徽章受组宽 100% 共同限制且允许收缩（min-width: 0），在父容器裁断前优先自身显示省略号
    expect(readComputedFlexShrink(badgeStyle)).toBe(1);
    expect(parseCssPx(badgeStyle.get('min-width'))).toBe(0);
    expect(badgeStyle.get('max-width')).toContain('100%');
    expect(badgeStyle.get('text-overflow')).toBe('ellipsis');
    expect(badgeStyle.get('overflow')).toBe('hidden');

    // `+N` 入口徽章严格不可收缩（flex-shrink: 0），确保始终可见可悬停读取其余引用全名
    expect(readComputedFlexShrink(overflowStyle)).toBe(0);

    // 提交标题保持可读且单行省略不与徽章重叠
    expect(parseCssPx(subjectStyle.get('min-width'))).toBe(0);
    expect(subjectStyle.get('text-overflow')).toBe('ellipsis');
    expect(subjectStyle.get('overflow')).toBe('hidden');
  });

  it('UI-4 与 P1-02 / P2-08：拒推清除同仓旧同步通知且不误清其他业务通知，同时伴随刷新失败时黄色横幅展示刷新告警', async () => {
    const snap = makeRepoSnapshot({ repoId: 'repo-ui4-unit' });
    let currentRefs = makeRefs(snap.repoId, snap.stateVersion);
    const gen = repoStore.selectRepo(snap.repoId);
    expect(repoStore.applySnapshot(snap, { generation: gen })).toBe(true);

    const ui = createShellViewState();
    const activityController = createActivityController({ activeRepoId: snap.repoId });
    activityController.syncRepoSnapshot?.(snap, { setActive: true });
    const repoOperationState = createRepoOperationState();
    const noticeHistory: ShellNoticeInput[] = [];
    let rescanCalls = 0;
    let pendingRescanResolver: ((snap: RepoSnapshot) => void) | null = null;
    let holdRescanPromise = false;

    let pushMode: 'success' | 'nff' | 'nff_refresh_failed' | 'network_error' =
      'success';
    setIpcTransportAdapter({
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        if (command === IPC_COMMANDS.REPO_PUSH) {
          if (pushMode === 'network_error') {
            const err: CommandError = {
              code: 'GitCliFailed',
              message: 'fatal: unable to access remote: Connection refused',
              retryable: true,
              details: null,
            };
            throw err;
          }
          const req = args?.request as { operationId: string };
          if (pushMode === 'success') {
            const nextSnap = makeRepoSnapshot({
              repoId: snap.repoId,
              stateVersion: (repoStore.snapshot?.stateVersion ?? snap.stateVersion) + 1,
            });
            currentRefs = makeRefs(snap.repoId, nextSnap.stateVersion);
            const resp: SyncOperationResponse = {
              operationId: req.operationId,
              snapshot: nextSnap,
              refs: currentRefs,
              hasConflicts: false,
              rejectedNonFastForward: false,
              diagnosticOutput: 'To origin\n   aaa..bbb main -> main',
            };
            return resp as T;
          }
          const currentSnap = repoStore.snapshot ?? snap;
          const resp: SyncOperationResponse = {
            operationId: req.operationId,
            snapshot: currentSnap,
            refs: currentRefs,
            hasConflicts: false,
            rejectedNonFastForward: true,
            refreshFailed: pushMode === 'nff_refresh_failed',
            refreshError:
              pushMode === 'nff_refresh_failed'
                ? '写后引用树读取超时（mock-timeout）'
                : null,
            diagnosticOutput: '! [rejected] main -> main (non-fast-forward)',
          };
          return resp as T;
        }
        if (command === IPC_COMMANDS.REPO_PULL) {
          const req = args?.request as { operationId: string };
          const nextSnap = makeRepoSnapshot({
            repoId: snap.repoId,
            stateVersion: (repoStore.snapshot?.stateVersion ?? snap.stateVersion) + 1,
            headOid: 'bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb',
          });
          currentRefs = makeRefs(snap.repoId, nextSnap.stateVersion);
          const resp: SyncOperationResponse = {
            operationId: req.operationId,
            snapshot: nextSnap,
            refs: currentRefs,
            hasConflicts: false,
            rejectedNonFastForward: false,
            diagnosticOutput: 'Updating aaa..bbb\nFast-forward',
          };
          return resp as T;
        }
        throw new Error(`未预期的 IPC 命令：${command}`);
      },
    });

    const syncOps = createSyncOperations({
      activityController,
      sanitizeToolbarError: (err) => err,
      redactActivityText: (text) => text,
      isSameActiveRepoSession: (repoId, capturedGen) =>
        repoStore.activeRepoId === repoId &&
        repoStore.selectionGeneration === capturedGen,
      isAnyOperationBusy: () => false,
      getActiveRepoRefs: () => currentRefs,
      getActivePullStrategy: () => 'merge',
      repoOperationState,
      setNotice: (notice) => {
        noticeHistory.push(notice);
        ui.setShellNotice(notice);
      },
      clearSyncNoticeForSession: (params) => ui.clearSyncNoticeForSession(params),
      switchToWorkingCopyView: () => {},
      loadRefsForActiveRepo: async () =>
        makeRefs(
          snap.repoId,
          repoStore.snapshot?.stateVersion ?? snap.stateVersion,
        ),
      rescanRepoSnapshot: async () => {
        rescanCalls += 1;
        if (holdRescanPromise) {
          return await new Promise<RepoSnapshot>((resolve) => {
            pendingRescanResolver = resolve;
          });
        }
        return repoStore.snapshot ?? snap;
      },
      applyTransactionalRepoAndRefs: ({ snapshot, capturedGen }) => {
        const applied = repoStore.applySnapshot(snapshot, {
          generation: capturedGen,
        });
        return { snapshotApplied: applied, refsApplied: applied };
      },
      cancelActiveSyncOperation: async () => true,
    });

    // 1. Push 成功（顶部出现绿色成功通知）-> 再次 Push 被非快进拒绝 -> 旧绿色成功通知必须清除
    pushMode = 'success';
    await syncOps.runSyncPush();
    expect(ui.activeShellNoticeMeta?.level).toBe('success');
    expect(ui.activeShellNoticeMeta?.origin?.domain).toBe('sync');

    pushMode = 'nff';
    await syncOps.runSyncPush();
    expect(ui.activeShellNoticeMeta).toBeNull();
    expect(repoOperationState.getActiveNffEntry(repoStore.snapshot)).not.toBeNull();

    // 2. 普通 Push 失败（顶部出现红色失败通知）-> 再次 Push 被非快进拒绝 -> 旧红色失败通知必须清除
    pushMode = 'network_error';
    await expect(syncOps.runSyncPush()).rejects.toMatchObject({
      code: 'GitCliFailed',
    });
    expect(ui.activeShellNoticeMeta?.level).toBe('error');

    pushMode = 'nff';
    await syncOps.runSyncPush();
    expect(ui.activeShellNoticeMeta).toBeNull();

    // 3. Pull 成功（顶部出现绿色 Pull 成功通知）-> 再次 Push 被非快进拒绝 -> 旧绿色 Pull 成功通知必须清除
    await syncOps.runSyncPull();
    expect(ui.activeShellNoticeMeta?.level).toBe('success');
    expect(repoOperationState.getActiveNffEntry(repoStore.snapshot)).toBeNull();

    pushMode = 'nff';
    await syncOps.runSyncPush();
    expect(ui.activeShellNoticeMeta).toBeNull();
    expect(repoOperationState.getActiveNffEntry(repoStore.snapshot)).not.toBeNull();

    // 4. 期间产生其他非同步业务通知（例如设置保存成功）-> 收到非快进拒推时绝不得误清该业务通知
    ui.setShellNotice({
      level: 'info',
      title: '仓库身份已保存',
      message: '已更新当前仓库的本地提交者身份。',
      nextStep: null,
    });
    await syncOps.runSyncPush();
    expect(ui.activeShellNoticeMeta?.title).toBe('仓库身份已保存');

    // 5. P2-08：非快进拒推同时 refreshFailed === true -> 补偿刷新在途期间黄色拒推横幅携带刷新失败告警，不恢复重复红色顶部通知，且触发补偿重扫与 Activity 记录
    ui.setShellNotice(null);
    rescanCalls = 0;
    holdRescanPromise = true;
    pushMode = 'nff_refresh_failed';
    await syncOps.runSyncPush();
    expect(ui.activeShellNoticeMeta).toBeNull();
    expect(rescanCalls).toBeGreaterThanOrEqual(1);
    const nffWithRefresh = repoOperationState.getActiveNffEntry(repoStore.snapshot);
    expect(nffWithRefresh).not.toBeNull();
    expect(nffWithRefresh?.refreshFailed).toBe(true);
    expect(nffWithRefresh?.refreshStatus).toBe('retrying');
    expect(nffWithRefresh?.refreshError).toContain('mock-timeout');

    const feedbackHtml = render(PushStatusFeedback, {
      props: {
        isRunning: false,
        activePhase: null,
        activePercent: null,
        isAuthWaiting: false,
        authWaitingHint: '',
        activeProgressMessage: null,
        canCancel: true,
        isCancelling: false,
        showNonFastForward: true,
        effectiveNonFastForwardDetail: nffWithRefresh?.detail ?? null,
        nonFastForwardRefreshFailed: nffWithRefresh?.refreshFailed === true,
        nonFastForwardRefreshError: nffWithRefresh?.refreshError ?? null,
        nonFastForwardRefreshStatus: nffWithRefresh?.refreshStatus,
        effectiveError: null,
        layout: 'docked',
        onCancel: () => {},
        onRequestPull: () => {},
        onDismissNonFastForward: () => {},
        onDismissError: () => {},
      },
    }).body;
    expect(feedbackHtml).toContain('data-testid="push-non-fast-forward-notice"');
    expect(feedbackHtml).toContain('data-refresh-failed="true"');
    expect(feedbackHtml).toContain('data-testid="push-nff-refresh-warning"');
    expect(feedbackHtml).toContain('写后状态刷新失败');
    expect(feedbackHtml).toContain('mock-timeout');

    // 放行补偿刷新成功后：刷新告警清除，真正的非快进拒推信息保留
    expect(pendingRescanResolver).not.toBeNull();
    pendingRescanResolver!(repoStore.snapshot ?? snap);
    pendingRescanResolver = null;
    holdRescanPromise = false;
    await Promise.resolve();
    await Promise.resolve();
    await Promise.resolve();
    const nffAfterRecovered = repoOperationState.getActiveNffEntry(repoStore.snapshot);
    expect(nffAfterRecovered).not.toBeNull();
    expect(nffAfterRecovered?.rejected).toBe(true);
    expect(nffAfterRecovered?.refreshFailed).toBe(false);
    expect(nffAfterRecovered?.refreshStatus).toBe('idle');
    expect(noticeHistory.length).toBeGreaterThanOrEqual(3);
  });

  it('P1-02 / P2-05 / P2-06：快照乱序拒推清旧成功通知、剥离「同步写入已成功」前缀，且补偿刷新成功/失败均正确收口', async () => {
    const snapV11 = makeRepoSnapshot({
      repoId: 'repo-r3-sync-unit',
      stateVersion: 11,
      headOid: '1111111111111111111111111111111111111111',
    });
    const snapV12SameHead = makeRepoSnapshot({
      repoId: 'repo-r3-sync-unit',
      stateVersion: 12,
      headOid: '1111111111111111111111111111111111111111',
    });
    const snapV13MovedHead = makeRepoSnapshot({
      repoId: 'repo-r3-sync-unit',
      stateVersion: 13,
      headOid: '2222222222222222222222222222222222222222',
    });
    let currentRefs = makeRefs(snapV11.repoId, snapV11.stateVersion);
    const gen = repoStore.selectRepo(snapV11.repoId);
    expect(repoStore.applySnapshot(snapV11, { generation: gen })).toBe(true);

    const ui = createShellViewState();
    const activityController = createActivityController({ activeRepoId: snapV11.repoId });
    activityController.syncRepoSnapshot?.(snapV11, { setActive: true });
    const repoOperationState = createRepoOperationState();

    let pushPlan:
      | 'success'
      | 'out_of_order_nff_same_head'
      | 'out_of_order_nff_moved_head'
      | 'nff_with_success_prefix_and_rescan_fail' = 'success';
    let rescanBehavior: 'succeed' | 'fail' = 'succeed';
    let pendingRescan:
      | { resolve: (snap: RepoSnapshot) => void; reject: (err: unknown) => void }
      | null = null;
    let deferRescan = false;

    setIpcTransportAdapter({
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        if (command !== IPC_COMMANDS.REPO_PUSH) {
          throw new Error(`未预期的 IPC 命令：${command}`);
        }
        const req = args?.request as { operationId: string };
        if (pushPlan === 'success') {
          return {
            operationId: req.operationId,
            snapshot: snapV11,
            refs: currentRefs,
            hasConflicts: false,
            rejectedNonFastForward: false,
            diagnosticOutput: 'To origin\n   000..111 main -> main',
          } as T;
        }
        if (pushPlan === 'out_of_order_nff_same_head') {
          // 模拟推送返回前较新快照 v12（同分支、同 HEAD）先到达
          expect(repoStore.applySnapshot(snapV12SameHead, { generation: gen })).toBe(true);
          activityController.syncRepoSnapshot?.(snapV12SameHead, { setActive: true });
          return {
            operationId: req.operationId,
            snapshot: snapV11,
            refs: currentRefs,
            hasConflicts: false,
            rejectedNonFastForward: true,
            refreshFailed: true,
            refreshError:
              '同步写入已成功，但后续引用树刷新失败：index.lock 正被外部进程占用',
            diagnosticOutput: '! [rejected] main -> main (non-fast-forward)',
          } as T;
        }
        if (pushPlan === 'out_of_order_nff_moved_head') {
          // 模拟推送返回前较新快照 v13（HEAD 已推进）先到达
          expect(repoStore.applySnapshot(snapV13MovedHead, { generation: gen })).toBe(true);
          activityController.syncRepoSnapshot?.(snapV13MovedHead, { setActive: true });
          return {
            operationId: req.operationId,
            snapshot: snapV11,
            refs: currentRefs,
            hasConflicts: false,
            rejectedNonFastForward: true,
            refreshFailed: false,
            refreshError: null,
            diagnosticOutput: '! [rejected] main -> main (non-fast-forward)',
          } as T;
        }
        return {
          operationId: req.operationId,
          snapshot: repoStore.snapshot ?? snapV12SameHead,
          refs: currentRefs,
          hasConflicts: false,
          rejectedNonFastForward: true,
          refreshFailed: true,
          refreshError: '同步写入已成功，但后续引用树刷新失败：refs 锁定超时',
          diagnosticOutput: '! [rejected] main -> main (non-fast-forward)',
        } as T;
      },
    });

    const syncOps = createSyncOperations({
      activityController,
      sanitizeToolbarError: (err) => err,
      redactActivityText: (text) => text,
      isSameActiveRepoSession: (repoId, capturedGen) =>
        repoStore.activeRepoId === repoId &&
        repoStore.selectionGeneration === capturedGen,
      isAnyOperationBusy: () => false,
      getActiveRepoRefs: () => currentRefs,
      getActivePullStrategy: () => 'merge',
      repoOperationState,
      setNotice: (notice) => ui.setShellNotice(notice),
      clearSyncNoticeForSession: (params) => ui.clearSyncNoticeForSession(params),
      switchToWorkingCopyView: () => {},
      loadRefsForActiveRepo: async () =>
        makeRefs(
          snapV11.repoId,
          repoStore.snapshot?.stateVersion ?? snapV11.stateVersion,
        ),
      rescanRepoSnapshot: async () => {
        if (deferRescan) {
          return await new Promise<RepoSnapshot>((resolve, reject) => {
            pendingRescan = { resolve, reject };
          });
        }
        if (rescanBehavior === 'fail') {
          const err: CommandError = {
            code: 'ExternalLock',
            message: '仓库存在外部 index.lock，补偿扫描失败',
            retryable: true,
            details: null,
          };
          throw err;
        }
        return repoStore.snapshot ?? snapV12SameHead;
      },
      applyTransactionalRepoAndRefs: ({ snapshot, capturedGen }) => {
        const applied = repoStore.applySnapshot(snapshot, {
          generation: capturedGen,
        });
        return { snapshotApplied: applied, refsApplied: applied };
      },
      cancelActiveSyncOperation: async () => true,
    });

    // 1. P1-02 + P2-05：先 Push 成功留存绿色通知 -> 再 Push 时 v12（同 HEAD）先到、v11 拒推后到
    pushPlan = 'success';
    await syncOps.runSyncPush();
    expect(ui.activeShellNoticeMeta?.level).toBe('success');

    deferRescan = true;
    pushPlan = 'out_of_order_nff_same_head';
    const oooResp = await syncOps.runSyncPush();
    // 保留 v12 快照单调性
    expect(repoStore.snapshot?.stateVersion).toBe(12);
    // 旧绿色推送成功通知必须被清除（绝不同时出现成功通知与拒推横幅）
    expect(ui.activeShellNoticeMeta).toBeNull();
    const oooNff = repoOperationState.getActiveNffEntry(repoStore.snapshot);
    expect(oooNff).not.toBeNull();
    expect(oooNff?.refreshFailed).toBe(true);
    expect(oooNff?.refreshStatus).toBe('retrying');
    // P2-05：控制器状态与返回给按钮的响应均已剥离「同步写入已成功」前缀
    expect(oooNff?.refreshError).not.toContain('同步写入已成功');
    expect(oooNff?.refreshError).toContain('后续引用树刷新失败');
    expect(oooResp?.refreshError).not.toContain('同步写入已成功');

    // 验证 derivePushViewState：外部受控优先且绝不回流「同步写入已成功」
    const viewWithDirtyLocal = derivePushViewState({
      pushState: null,
      rejectedNonFastForward: true,
      nonFastForwardDetail: oooNff?.detail ?? null,
      nonFastForwardRefreshFailed: oooNff?.refreshFailed === true,
      nonFastForwardRefreshError: oooNff?.refreshError ?? null,
      nonFastForwardRefreshStatus: oooNff?.refreshStatus,
      currentNffBinding: {
        repoId: snapV12SameHead.repoId,
        branchName: snapV12SameHead.headBranch,
        headOid: snapV12SameHead.headOid,
      },
      pendingPush: false,
      localCancelling: false,
      localError: null,
      localNonFastForwardRecord: {
        repoId: snapV12SameHead.repoId,
        branchName: snapV12SameHead.headBranch,
        headOid: snapV12SameHead.headOid,
        detail: '! [rejected] main -> main',
        refreshFailed: true,
        refreshError: '同步写入已成功，但后续引用树刷新失败：dirty-local',
      },
      dismissedExternalErrorRef: null,
      dismissedExternalNff: false,
    });
    expect(viewWithDirtyLocal.effectiveNonFastForwardRefreshError).not.toContain(
      '同步写入已成功',
    );
    expect(viewWithDirtyLocal.effectiveNonFastForwardRefreshError).toContain(
      'index.lock',
    );

    // 2. P2-06 路径 A：补偿刷新成功后移除「正在尝试补偿刷新」告警，保留真正非快进拒推信息
    expect(pendingRescan).not.toBeNull();
    pendingRescan!.resolve(snapV12SameHead);
    pendingRescan = null;
    await Promise.resolve();
    await Promise.resolve();
    await Promise.resolve();
    const afterSuccess = repoOperationState.getActiveNffEntry(repoStore.snapshot);
    expect(afterSuccess).not.toBeNull();
    expect(afterSuccess?.rejected).toBe(true);
    expect(afterSuccess?.refreshFailed).toBe(false);
    expect(afterSuccess?.refreshStatus).toBe('idle');

    // 3. P2-06 路径 B：补偿刷新失败时切换为 failed 状态并展示中文手动刷新提示（不再停留在「正在尝试」）
    pushPlan = 'nff_with_success_prefix_and_rescan_fail';
    rescanBehavior = 'fail';
    await syncOps.runSyncPush();
    expect(pendingRescan).not.toBeNull();
    pendingRescan!.reject({
      code: 'ExternalLock',
      message: '仓库存在外部 index.lock，补偿扫描失败',
      retryable: true,
      details: null,
    } satisfies CommandError);
    pendingRescan = null;
    deferRescan = false;
    await Promise.resolve();
    await Promise.resolve();
    await Promise.resolve();

    const afterFail = repoOperationState.getActiveNffEntry(repoStore.snapshot);
    expect(afterFail).not.toBeNull();
    expect(afterFail?.rejected).toBe(true);
    expect(afterFail?.refreshFailed).toBe(true);
    expect(afterFail?.refreshStatus).toBe('failed');
    const failedBannerHtml = render(PushStatusFeedback, {
      props: {
        isRunning: false,
        activePhase: null,
        activePercent: null,
        isAuthWaiting: false,
        authWaitingHint: '',
        activeProgressMessage: null,
        canCancel: true,
        isCancelling: false,
        showNonFastForward: true,
        effectiveNonFastForwardDetail: afterFail?.detail ?? null,
        nonFastForwardRefreshFailed: true,
        nonFastForwardRefreshError: afterFail?.refreshError ?? null,
        nonFastForwardRefreshStatus: afterFail?.refreshStatus,
        effectiveError: null,
        layout: 'docked',
        onCancel: () => {},
        onRequestPull: () => {},
        onDismissNonFastForward: () => {},
        onDismissError: () => {},
      },
    }).body;
    expect(failedBannerHtml).toContain('data-refresh-status="failed"');
    expect(failedBannerHtml).toContain('手动核对仓库状态');
    expect(failedBannerHtml).not.toContain('正在尝试补偿刷新');
    expect(failedBannerHtml).not.toContain('同步写入已成功');

    // 4. P1-02 反向乱序：较新快照 v13（HEAD 已变化）先到 -> 旧 v11 拒推响应后到 -> 已被取代，不得激活拒推也不误清无关通知
    ui.setShellNotice({
      level: 'info',
      title: '其他业务通知',
      message: '无关业务消息必须保留',
      nextStep: null,
    });
    pushPlan = 'out_of_order_nff_moved_head';
    const supersededResp = await syncOps.runSyncPush();
    expect(supersededResp?.rejectedNonFastForward).toBe(false);
    expect(repoOperationState.getActiveNffEntry(repoStore.snapshot)).toBeNull();
    expect(ui.activeShellNoticeMeta?.title).toBe('其他业务通知');
  });

  it('P2-01：bootstrap 失败后保持前台认证与提交保护、展示中文错误与重试入口', async () => {
    const failedHtml = render(CloneDialog, {
      props: {
        open: true,
        folderId: null,
        suggestedTargetPath: '/tmp/clones',
        isolatedMode: false,
        isolationStatePending: false,
        isolationStateFailed: true,
        isolationErrorMessage: 'IPC ping handshake failed',
        onRetryIsolationCheck: () => {},
        onClose: () => {},
        onCloned: () => {},
      },
    }).body;
    expect(failedHtml).toContain('data-testid="clone-isolation-failed-hint"');
    expect(failedHtml).toContain('运行环境初始化失败');
    expect(failedHtml).toContain('data-testid="clone-isolation-retry-btn"');
    expect(failedHtml).toMatch(
      /<select\b[^>]*data-testid="clone-auth-mode-select"[^>]*\bdisabled\b[^>]*>/,
    );
    expect(failedHtml).toMatch(
      /<option\b[^>]*value="foregroundInteractive"[^>]*\bdisabled\b[^>]*>/,
    );
    expect(failedHtml).toMatch(
      /<button\b[^>]*data-testid="clone-submit-btn"[^>]*\bdisabled\b[^>]*>/,
    );

    const submitted: CloneRepoRequest[] = [];
    let isFailed = true;
    const controller = createCloneDialogController({
      initialSuggestedTargetPath: '/tmp/clones',
      initialFolderId: null,
      isOpen: () => true,
      getIsolatedMode: () => false,
      getIsolationStatePending: () => false,
      getIsolationStateFailed: () => isFailed,
      getSuggestedTargetPath: () => '/tmp/clones',
      getCloneRepo: () => async (req) => {
        submitted.push(req);
        return {
          operationId: req.operationId,
          terminalKind: 'completed',
          repoId: 'repo-after-retry',
          worktreePath: req.targetPath,
          cleanupStatus: 'NotNeeded',
          retainedTempPath: null,
        };
      },
      getCancelClone: () => undefined,
      getCreateChannel: () => (opId) => ({
        isDisposed: false,
        isCancelled: false,
        rawChannel: { opId },
        cancel() {},
        dispose() {},
        close() {},
      }),
      getGenerateOperationId: () => () => 'op-clone-p2-01',
      getCheckTargetPath: () => undefined,
      onCloned: () => {},
    });

    controller.setRemoteUrl('https://example.com/org/p201.git');
    controller.setAuthMode('nonInteractive');
    expect(controller.getState().authMode).toBe('foregroundInteractive');
    await controller.submitClone();
    expect(submitted).toHaveLength(0);

    // 重试引导成功后恢复可用
    isFailed = false;
    await controller.submitClone();
    expect(submitted).toHaveLength(1);
    expect(submitted[0].authMode).toBe('foregroundInteractive');
  });

  it('P2-04：1280px 工具栏四合一父容器最小宽与子项对齐、补全冲突态 Branch dirty * 与全行 13 处间距后 <= 1264px，且短仓名满足宽度不截断预算', () => {
    const appCss = fs.readFileSync(path.join(REPO_ROOT, 'src/app.css'), 'utf8');
    const repoSummarySrc = fs.readFileSync(
      path.join(REPO_ROOT, 'src/components/toolbar/ToolbarRepoSummary.svelte'),
      'utf8',
    );
    const branchSrc = fs.readFileSync(
      path.join(REPO_ROOT, 'src/components/toolbar/Branch.svelte'),
      'utf8',
    );

    const mergingConflictSnap = makeRepoSnapshot({
      worktreePath:
        '/tmp/enterprise-monorepo-super-long-repository-name-with-conflicts',
      headBranch: 'feature/team-platform/very-long-branch-name-merging-2026',
      operationKind: 'Merging',
      conflictCount: 4,
      conflictedPaths: ['a.txt', 'b.txt', 'c.txt', 'd.txt'],
      files: ['a.txt', 'b.txt', 'c.txt', 'd.txt'].map((filePath) => ({
        repoPath: filePath,
        displayPath: filePath,
        oldPath: null,
        indexStatus: 'Conflicted' as const,
        worktreeStatus: 'Conflicted' as const,
        isConflicted: true,
      })),
    });
    const html = render(ToolbarRepoSummary, {
      props: {
        repoSummary: buildToolbarRepoSummary(mergingConflictSnap),
        onTriggerQuickSwitch: () => {},
        quickSwitchShortcutLabel: 'Cmd+Shift+O',
      },
    }).body;
    expect(html).toContain('data-has-status-badges="true"');
    expect(html).toContain('data-has-both-status-badges="true"');
    expect(html).toContain('data-testid="toolbar-operation-badge"');
    expect(html).toContain('data-testid="toolbar-conflict-badge"');

    const root = { tag: 'html', children: [] };
    parseSsrHtmlToStaticDomTree(html, {
      parent: root,
      defaultScope: 'ToolbarRepoSummary',
    });
    const engine1280 = createStaticStyleEngine(
      [
        { source: appCss },
        { source: repoSummarySrc, componentScope: 'ToolbarRepoSummary' },
        { source: branchSrc, componentScope: 'Branch' },
      ],
      { viewportWidth: 1280, colorScheme: 'light' },
    );

    const summaryNode = findStaticNodeByTestId(root, 'toolbar-repo-summary')!;
    const switcherNode = findStaticNodeByTestId(root, 'toolbar-repo-switcher')!;
    const headNode = findStaticNodeByTestId(root, 'toolbar-head-badge')!;
    const opNode = findStaticNodeByTestId(root, 'toolbar-operation-badge')!;
    const conflictNode = findStaticNodeByTestId(root, 'toolbar-conflict-badge')!;

    const summaryStyle = engine1280.computeStyle(summaryNode);
    const switcherStyle = engine1280.computeStyle(switcherNode);
    const headStyle = engine1280.computeStyle(headNode);
    const opStyle = engine1280.computeStyle(opNode);
    const conflictStyle = engine1280.computeStyle(conflictNode);

    // 操作徽章与冲突徽章均允许收缩并隐藏溢出（保留完整 title），不再是 flex-shrink: 0 不可压缩死块
    expect(readComputedFlexShrink(opStyle)).toBeGreaterThan(0);
    expect(readComputedFlexShrink(conflictStyle)).toBeGreaterThan(0);
    expect(opStyle.get('overflow')).toBe('hidden');
    expect(conflictStyle.get('overflow')).toBe('hidden');

    const statusRepoMin = parseCssPx(
      switcherStyle.variables.get('--toolbar-status-repo-min-width'),
    )!;
    const statusHeadMin = parseCssPx(
      headStyle.variables.get('--toolbar-status-head-min-width'),
    )!;
    const opMin = parseCssPx(opStyle.variables.get('--toolbar-op-min-width'))!;
    const conflictMin = parseCssPx(
      conflictStyle.variables.get('--toolbar-conflict-min-width'),
    )!;
    const groupGap = parseCssPx(
      summaryStyle.variables.get('--toolbar-group-gap'),
    )!;
    const toolbarPadX =
      parseCssPx(summaryStyle.variables.get('--toolbar-pad-x')) ?? 8;
    const toolbarGap =
      parseCssPx(summaryStyle.variables.get('--toolbar-gap')) ?? 4;
    const branchLabelMin =
      parseCssPx(summaryStyle.variables.get('--toolbar-branch-label-min-width')) ?? 32;
    const availableWidth1280 = 1280 - toolbarPadX * 2;

    const fourBadgeSummaryMinWidth =
      statusRepoMin + statusHeadMin + opMin + conflictMin + groupGap * 3;
    const summaryContainerMinWidth = parseCssPx(
      summaryStyle.variables.get('--toolbar-summary-status-min-width'),
    )!;
    // P2-04：父容器最小宽与四合一子项紧凑预算严格一致（210px === 210px），消除 184px vs 210px 的 26px 缺口
    expect(summaryStyle.get('min-width')).toContain(
      `${summaryContainerMinWidth}px`,
    );
    expect(summaryContainerMinWidth).toBe(fourBadgeSummaryMinWidth);

    // 1280px 冲突脏态 Branch 按钮（隐藏装饰图标后保留 border/pad 14 + label 32 + gap 4 + dirty * 8 + gap 4 + caret 12 = 74px）
    const dirtyBranchMinWidth = 14 + branchLabelMin + 4 + 8 + 4 + 12;
    // 全行精确计入 13 处真实嵌套间距（顶层 5 + ShellViewBar 1 + ActionGroup 2 + M11c 3 + SyncRoot 1 + SyncControls 1）
    const allNestedGapsPx = toolbarGap * 5 + groupGap * 7 + 4;
    const fullRowBudgetWithMergingAndConflicts =
      summaryContainerMinWidth +
      1 +
      226 +
      72 +
      1 +
      58 +
      dirtyBranchMinWidth +
      1 +
      132 +
      270 +
      46 +
      114 +
      allNestedGapsPx;
    expect(fullRowBudgetWithMergingAndConflicts).toBeLessThanOrEqual(
      availableWidth1280,
    );

    // P2-04：常规短仓名（repo-main）恢复既有结构与文本断言，并验证生产样式真实消费常规下限变量而非未绑定估算
    const shellViewBarSrc = fs.readFileSync(
      path.join(REPO_ROOT, 'src/app/ShellViewBar.svelte'),
      'utf8',
    );
    expect(shellViewBarSrc).toContain('var(--toolbar-pill-min-width)');
    expect(repoSummarySrc).toContain('var(--toolbar-summary-normal-min-width)');
    expect(repoSummarySrc).toContain('var(--toolbar-normal-repo-min-width)');
    expect(repoSummarySrc).toContain('var(--toolbar-normal-head-min-width)');

    const normalHtml = render(ToolbarRepoSummary, {
      props: {
        repoSummary: buildToolbarRepoSummary(
          makeRepoSnapshot({ worktreePath: '/tmp/repo-main', headBranch: 'main' }),
        ),
        onTriggerQuickSwitch: () => {},
      },
    }).body;
    expect(normalHtml).toContain('data-has-status-badges="false"');
    expect(normalHtml).toContain('repo-main');

    const normalRoot = { tag: 'html', children: [] };
    parseSsrHtmlToStaticDomTree(normalHtml, {
      parent: normalRoot,
      defaultScope: 'ToolbarRepoSummary',
    });
    const normalSummary = findStaticNodeByTestId(
      normalRoot,
      'toolbar-repo-summary',
    )!;
    const normalSwitcher = findStaticNodeByTestId(
      normalRoot,
      'toolbar-repo-switcher',
    )!;
    const normalRepoName = findStaticNodeByTestId(
      normalRoot,
      'toolbar-repo-name',
    )!;
    const normalHead = findStaticNodeByTestId(normalRoot, 'toolbar-head-badge')!;
    const normalSummaryStyle = engine1280.computeStyle(normalSummary);
    const normalSwitcherStyle = engine1280.computeStyle(normalSwitcher);
    const normalRepoNameStyle = engine1280.computeStyle(normalRepoName);
    const normalHeadStyle = engine1280.computeStyle(normalHead);

    const normalSummaryMinWidth = parseCssPx(
      normalSummaryStyle.variables.get('--toolbar-summary-normal-min-width'),
    )!;
    const normalRepoMinWidth = parseCssPx(
      normalSwitcherStyle.variables.get('--toolbar-normal-repo-min-width'),
    )!;
    const repoMaxWidth = parseCssPx(
      normalSwitcherStyle.variables.get('--toolbar-repo-max-width'),
    )!;
    const normalHeadMinWidth = parseCssPx(
      normalHeadStyle.variables.get('--toolbar-normal-head-min-width'),
    )!;
    // 常规无状态徽章父容器与子项 min-width 均由生产 CSS 真实绑定，消除回退 184px/76px 截断短仓名风险
    expect(normalSummaryStyle.get('min-width')).toContain(
      `${normalSummaryMinWidth}px`,
    );
    expect(normalSwitcherStyle.get('min-width')).toContain(
      `${normalRepoMinWidth}px`,
    );
    expect(normalHeadStyle.get('min-width')).toContain(
      `${normalHeadMinWidth}px`,
    );
    expect(normalRepoMinWidth + groupGap + normalHeadMinWidth).toBe(
      normalSummaryMinWidth,
    );
    // repo-main（9 个 ASCII 字符 × 7.5px ≈ 68px）+ 按钮内边距/边框 14px + 图标 14px + 下拉箭头 12px + 双间距 8px = 116px
    const requiredShortRepoWidthPx = Math.ceil(9 * 7.5) + 14 + 14 + 12 + 8;
    expect(normalRepoMinWidth).toBeGreaterThanOrEqual(requiredShortRepoWidthPx);
    expect(repoMaxWidth).toBeGreaterThanOrEqual(requiredShortRepoWidthPx);
    // 常规态（即使右侧挂满长 Ref 72px、8 位分叉与全部按钮，无状态徽章且无 dirty *）1280px 整行最小总宽严格 <= 1264px
    const cleanBranchMinWidth = 14 + branchLabelMin + 4 + 12;
    const rightMinWidthWithoutDirty =
      1 + 226 + 72 + 1 + 58 + cleanBranchMinWidth + 1 + 132 + 270 + 46 + 114 + allNestedGapsPx;
    expect(normalSummaryMinWidth + rightMinWidthWithoutDirty).toBeLessThanOrEqual(
      availableWidth1280,
    );
    const availableSummaryWidth = availableWidth1280 - rightMinWidthWithoutDirty;
    expect(availableSummaryWidth).toBeGreaterThanOrEqual(normalSummaryMinWidth);
    // 短仓名按钮收缩权重低于分支徽章，且文本节点保留省略防超长溢出约束
    expect(readComputedFlexShrink(normalSwitcherStyle)).toBeLessThan(
      readComputedFlexShrink(normalHeadStyle),
    );
    expect(normalRepoNameStyle.get('overflow')).toBe('hidden');
    expect(normalRepoNameStyle.get('text-overflow')).toBe('ellipsis');
    expect(parseCssPx(normalRepoNameStyle.get('min-width'))).toBe(0);
  });

  it('P2-04：History 徽章折叠算法与 CSS @media (max-width: 960px) 断点及 42%/58% 比例完全一致，覆盖反例与窄中栏', () => {
    // 1. 复审报告精确反例：900px 窗口、380px 行、26px 单泳道图列、单父普通提交、两枚 11 字符 ASCII 引用（合计约 174px）
    const counterExampleBudget = resolveCommitRefBadgeGroupBudgetPx({
      availableRowWidthPx: 380,
      windowWidthPx: 900,
      graphColumnWidthPx: 26,
      hasKindTag: false,
    });
    expect(counterExampleBudget.isCompactViewport).toBe(true);
    expect(counterExampleBudget.groupRatio).toBeCloseTo(0.42, 4);
    expect(counterExampleBudget.maxBadgeWidthPx).toBeLessThanOrEqual(112);
    // CSS 实际组宽上限：floor((380 - 4 - 8 - 26 - 6) * 0.42) = floor(336 * 0.42) = 141px
    expect(counterExampleBudget.groupBudgetPx).toBe(141);

    const twoAsciiBadges = parseCommitRefBadges(['feature/abc', 'origin/main']);
    const counterPartition = partitionCommitRefBadges(twoAsciiBadges, {
      availableGroupWidthPx: counterExampleBudget.groupBudgetPx,
      maxBadgeWidthPx: counterExampleBudget.maxBadgeWidthPx,
    });
    expect(counterPartition.visible).toHaveLength(1);
    expect(counterPartition.hidden).toHaveLength(1);
    expect(counterPartition.overflowTitle).toContain('origin/main');

    // 2. 紧凑窗口但中栏宽于 360px（900px 窗口、440px 中栏）：仍使用 42% 比例与 112px 上限
    const compactWideMiddle = resolveCommitRefBadgeGroupBudgetPx({
      availableRowWidthPx: 440,
      windowWidthPx: 900,
      graphColumnWidthPx: 26,
      hasKindTag: false,
    });
    expect(compactWideMiddle.isCompactViewport).toBe(true);
    expect(compactWideMiddle.groupRatio).toBeCloseTo(0.42, 4);
    expect(compactWideMiddle.groupBudgetPx).toBe(Math.floor((440 - 4 - 8 - 26 - 6) * 0.42));

    // 3. 宽窗口极窄中栏（1280px 窗口、280px 中栏、40px 图列）：遵循 58% 比例且扣除 4px 间距后受 96px 标题保底约束（214 - 4 - 96 = 114px）
    const wideWindowNarrowMiddle = resolveCommitRefBadgeGroupBudgetPx({
      availableRowWidthPx: 280,
      windowWidthPx: 1280,
      graphColumnWidthPx: 40,
      hasKindTag: false,
    });
    expect(wideWindowNarrowMiddle.isCompactViewport).toBe(false);
    expect(wideWindowNarrowMiddle.groupRatio).toBeCloseTo(0.58, 4);
    const cssMaxAt1280 = Math.floor((280 - 6 - 12 - 40 - 8) * 0.58);
    expect(wideWindowNarrowMiddle.groupBudgetPx).toBeLessThanOrEqual(cssMaxAt1280);
    expect(wideWindowNarrowMiddle.groupBudgetPx).toBe(114);
    expect(214 - wideWindowNarrowMiddle.groupBudgetPx - 4).toBeGreaterThanOrEqual(96);

    // 4. 优先使用实测 .commit-subject-line 宽度（336px，900px 窗口 -> 141px）
    const measuredBudget = resolveCommitRefBadgeGroupBudgetPx({
      availableRowWidthPx: 500,
      windowWidthPx: 900,
      measuredSubjectLineWidthPx: 336,
      graphColumnWidthPx: 26,
      hasKindTag: false,
    });
    expect(measuredBudget.groupBudgetPx).toBe(141);
  });
});
