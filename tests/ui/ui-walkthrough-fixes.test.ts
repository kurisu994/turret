// 2026-12-26 桌面实机走查 6 项 P1/P2 修复端到端 UI 回归测试（真实挂载 App.svelte）：
// 1. P1-1：默认 / 合并冲突横幅 / 分离头横幅下未配置 AI 压缩为单行极简态，Composer 固定贴底操作栏与最小可读高度不裁切；
// 2. P1-2：含远端分叉差值（↑3 ↓1 分叉）下 Working Copy 与 History（带 Ref 徽章）视图工具栏关键操作完整可达；
// 3. P1-3：900px 窄窗侧栏 Working Copy 无无用 chevron 占位、核心导航项与 Fetch 时间完整可读；
// 4. P2-1：History 列表与 CommitDetails 展示宿主本地时区时间并保留标准 ISO datetime；
// 5. P2-2：分离头状态下三处契约与操作入口（侧栏建分支 / 主横幅在此创建分支）均保持完好可操作；
// 6. P2-3：从 Bookmarks 打开新窗或聚焦已有窗仅顶栏 shell-notice-bar 显示单一提示横幅，面板内不再重复渲染双横幅，且面板内部操作提示正常。

import fs from 'node:fs';
import path from 'node:path';
import { afterEach, describe, expect, it, vi } from 'vitest';
import {
  DEFAULT_DIFF_THRESHOLDS,
  DEFAULT_MAIN_LAYOUT,
  IPC_COMMANDS,
  MIN_WINDOW_WIDTH,
  setIpcTransportAdapter,
  type AppBootstrapResponse,
  type FileStatusEntry,
  type IpcTransportAdapter,
  type LayoutSnapshot,
  type WindowKind,
} from '$lib/ipc';
import type {
  BookmarkMutationRequest,
  BookmarkStoreSnapshot,
  CommitDetailResponse,
  CommitHistoryPage,
  RefTreeSnapshot,
  WindowFocusRequest,
  WindowFocusResponse,
} from '$lib/ipc_m11';
import { actionsStore } from '$stores/actions.svelte';
import { draftStore } from '$stores/draft.svelte';
import { layoutStore } from '$stores/layout.svelte';
import { repoStore } from '$stores/repo.svelte';
import {
  formatCommitIsoTimestamp,
  formatCommitTimestamp,
} from '../../src/components/commit-list/commit-list-refs';
import {
  compileClientSvelteComponent,
  createInMemorySvelteRenderer,
  flushMicrotasks,
  flushSync,
  makeSnapshot,
  mount,
  unmount,
  type TestElementNode,
} from './a-shared';

function makeOid(seed: number): string {
  return seed.toString(16).padStart(40, '0');
}

function asIpcResult<T>(value: unknown): T {
  return value as T;
}

function readRequestArg<T>(args: Record<string, unknown> | undefined): T {
  const raw: unknown = args ? Reflect.get(args, 'request') : undefined;
  return raw as T;
}

function readArgString(args: Record<string, unknown> | undefined, key: string): string | null {
  const raw: unknown = args ? Reflect.get(args, key) : undefined;
  return typeof raw === 'string' ? raw : null;
}

async function flushAsyncTicks(rounds = 14): Promise<void> {
  await flushMicrotasks(rounds);
  flushSync();
}

function makeMockBootstrap(): AppBootstrapResponse {
  return {
    appName: 'Turret',
    appVersion: '0.1.0-walkthrough-fix',
    platform: 'macos',
    arch: 'aarch64',
    gitAvailable: true,
    gitVersion: 'git version 2.54.0',
    appDataDir: '/tmp/turret-walkthrough-fix-app-data',
    defaultLayout: structuredClone(DEFAULT_MAIN_LAYOUT),
    diffThresholds: structuredClone(DEFAULT_DIFF_THRESHOLDS),
  };
}

function makeFileEntry(
  repoPath: string,
  overrides: Partial<FileStatusEntry> = {},
): FileStatusEntry {
  return {
    repoPath,
    displayPath: overrides.displayPath ?? repoPath,
    indexStatus: overrides.indexStatus ?? 'Modified',
    worktreeStatus: overrides.worktreeStatus ?? 'Modified',
    oldPath: overrides.oldPath ?? null,
    isConflicted: overrides.isConflicted ?? false,
  };
}

let logicalNowMs = 1_766_800_000_000;

function advanceLogicalClockMs(deltaMs: number): void {
  logicalNowMs += deltaMs;
}

async function openRepoThroughToolbar(
  host: ReturnType<typeof createInMemorySvelteRenderer>,
  root: TestElementNode,
  repoPath: string,
): Promise<void> {
  advanceLogicalClockMs(120);
  const openBtn = host.findByTestId(root, 'toolbar-btn-open-repo');
  expect(openBtn).not.toBeNull();
  host.dispatchEvent(openBtn!, 'click');
  await flushAsyncTicks(6);
  const pathInput = host.findByTestId(root, 'toolbar-open-repo-input');
  const form = host.findByTestId(root, 'toolbar-open-repo-prompt');
  expect(pathInput).not.toBeNull();
  expect(form).not.toBeNull();
  pathInput!.value = repoPath;
  host.dispatchEvent(pathInput!, 'input');
  advanceLogicalClockMs(120);
  host.dispatchEvent(form!, 'submit', { preventDefault: () => {} });
  await flushAsyncTicks(16);
}

afterEach(() => {
  vi.restoreAllMocks();
  setIpcTransportAdapter(null);
  repoStore.reset();
  draftStore.reset();
  layoutStore.reset();
  actionsStore.setFocusState('working_copy', false);
});

describe('2026-12-26 桌面实机走查 P1/P2 综合 UI 回归测试', () => {
  it('P1-1 / P1-2 / P1-3 / P2-1：常规分叉仓、冲突横幅、900px 窄窗侧栏与 History 本地化时间端到端回归', async () => {
    vi.spyOn(Date, 'now').mockImplementation(() => logicalNowMs);
    const repoMain = 'repo-walk-main';
    const repoConflict = 'repo-walk-conflict';
    const headOid = makeOid(801);
    const parentOid = makeOid(800);
    // 2026-12-26T01:33:00Z
    const commitTimestampSec = Math.floor(Date.UTC(2026, 11, 26, 1, 33, 0) / 1000);
    const expectedLocalTime = formatCommitTimestamp(commitTimestampSec);
    const expectedIsoTime = formatCommitIsoTimestamp(commitTimestampSec);

    const mainSnap = makeSnapshot({
      repoId: repoMain,
      worktreePath: `/tmp/${repoMain}`,
      gitDirPath: `/tmp/${repoMain}/.git`,
      stateVersion: 2,
      indexVersion: 2,
      headKind: 'Normal',
      headBranch: 'main',
      headOid,
      files: [
        makeFileEntry('src/ui/graph/layout.ts', {
          indexStatus: 'Modified',
          worktreeStatus: 'Modified',
        }),
        makeFileEntry('docs/guide.md', {
          indexStatus: 'Added',
          worktreeStatus: 'Unmodified',
        }),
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
    });

    const conflictSnap = makeSnapshot({
      repoId: repoConflict,
      worktreePath: `/tmp/${repoConflict}`,
      gitDirPath: `/tmp/${repoConflict}/.git`,
      stateVersion: 3,
      indexVersion: 1,
      headKind: 'Normal',
      headBranch: 'main',
      headOid: makeOid(802),
      operationKind: 'Merging',
      conflictCount: 2,
      conflictedPaths: ['README.md', 'src-config.ts'],
      files: [
        makeFileEntry('README.md', {
          indexStatus: 'Conflicted',
          worktreeStatus: 'Conflicted',
          isConflicted: true,
        }),
        makeFileEntry('src-config.ts', {
          indexStatus: 'Conflicted',
          worktreeStatus: 'Conflicted',
          isConflicted: true,
        }),
      ],
      allowedActions: {
        hasStagedChanges: false,
        canCommit: false,
        canStage: true,
        canUnstage: false,
        canContinueOperation: false,
        canSkipOperation: false,
        canAbortOperation: true,
        canCreateBranchAtHead: true,
      },
    });

    const mainRefs: RefTreeSnapshot = {
      repoId: repoMain,
      stateVersion: mainSnap.stateVersion,
      headRef: 'refs/heads/main',
      headOid,
      dirty: true,
      lastFetchTimestampMs: Date.now() - 9 * 60_000,
      localBranches: [
        {
          fullName: 'refs/heads/main',
          shortName: 'main',
          kind: 'LocalBranch',
          targetOid: headOid,
          isHead: true,
          upstreamFullName: 'refs/remotes/origin/main',
          aheadBehind: { ahead: 3, behind: 1, diverged: true },
          remoteName: null,
        },
      ],
      remoteBranches: [
        {
          fullName: 'refs/remotes/origin/main',
          shortName: 'origin/main',
          kind: 'RemoteBranch',
          targetOid: parentOid,
          isHead: false,
          upstreamFullName: null,
          aheadBehind: null,
          remoteName: 'origin',
        },
      ],
      tags: [],
    };

    const historyPage: CommitHistoryPage = {
      repoId: repoMain,
      refName: null,
      requestId: 'req-hist-1',
      stateVersion: mainSnap.stateVersion,
      entries: [
        {
          oid: headOid,
          shortOid: headOid.slice(0, 7),
          subject: 'feat(ui): 校验本地时间展示',
          authorName: 'Tao Hu',
          authorEmail: 'taohu@turret.local',
          authorTimestampSec: commitTimestampSec,
          committerTimestampSec: commitTimestampSec,
          parentOids: [parentOid],
          refBadges: ['HEAD -> main'],
          isHead: true,
          isMerge: false,
          isRoot: false,
        },
      ],
      nextCursor: null,
      hasMore: false,
    };

    const commitDetail: CommitDetailResponse = {
      repoId: repoMain,
      requestId: 'req-detail-1',
      commitOid: headOid,
      subject: 'feat(ui): 校验本地时间展示',
      body: '核对历史列表与详情头本地时区一致。',
      authorName: 'Tao Hu',
      authorEmail: 'taohu@turret.local',
      authorTimestampSec: commitTimestampSec,
      committerName: 'Tao Hu',
      committerEmail: 'taohu@turret.local',
      committerTimestampSec: commitTimestampSec,
      parentOids: [parentOid],
      parents: [{ oid: parentOid, shortOid: parentOid.slice(0, 7), subject: 'init' }],
      selectedParentOid: parentOid,
      refBadges: ['HEAD -> main'],
      files: [],
    };

    const transport: IpcTransportAdapter = {
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        if (command === IPC_COMMANDS.APP_BOOTSTRAP) {
          return asIpcResult<T>(makeMockBootstrap());
        }
        if (command === IPC_COMMANDS.LAYOUT_LOAD) {
          const reqRepoId = readArgString(args, 'repoId');
          const rawKind = readArgString(args, 'windowKind');
          const windowKind: WindowKind = rawKind === 'bookmarks' ? 'bookmarks' : 'main';
          const layout: LayoutSnapshot = {
            ...structuredClone(DEFAULT_MAIN_LAYOUT),
            repoId: reqRepoId,
            windowKind,
          };
          return asIpcResult<T>(layout);
        }
        if (command === IPC_COMMANDS.LAYOUT_SAVE) {
          return asIpcResult<T>(undefined);
        }
        if (command === IPC_COMMANDS.BOOKMARKS_LIST) {
          return asIpcResult<T>({
            schemaVersion: 1,
            folders: [],
            bookmarks: [],
            recents: [],
          });
        }
        if (command === IPC_COMMANDS.ACTION_DISPATCH) {
          const actionId = readArgString(args, 'actionId') ?? '';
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
        if (command === IPC_COMMANDS.WINDOW_FOCUS_OR_OPEN_REPO) {
          const req = readRequestArg<WindowFocusRequest>(args);
          const target = req.path.includes(repoConflict) ? conflictSnap : mainSnap;
          const res: WindowFocusResponse = {
            outcome: 'OpenedNew',
            windowLabel: 'main',
            repoId: target.repoId,
            canonicalWorktreePath: target.worktreePath,
            canonicalGitDirPath: target.gitDirPath,
            snapshot: structuredClone(target),
          };
          return asIpcResult<T>(res);
        }
        if (command === IPC_COMMANDS.REPO_LIST_REFS) {
          const req = readRequestArg<{ repoId: string }>(args);
          if (req.repoId === repoConflict) {
            return asIpcResult<T>({
              ...structuredClone(mainRefs),
              repoId: repoConflict,
              stateVersion: conflictSnap.stateVersion,
              headOid: conflictSnap.headOid,
            });
          }
          return asIpcResult<T>(structuredClone(mainRefs));
        }
        if (command === IPC_COMMANDS.REPO_LIST_HISTORY) {
          const req = readRequestArg<{ requestId: string; refName: string | null }>(args);
          return asIpcResult<T>({
            ...structuredClone(historyPage),
            requestId: req.requestId,
            refName: req.refName,
          });
        }
        if (command === IPC_COMMANDS.REPO_GET_COMMIT_DETAIL) {
          const req = readRequestArg<{ requestId: string }>(args);
          return asIpcResult<T>({
            ...structuredClone(commitDetail),
            requestId: req.requestId,
          });
        }
        if (command === IPC_COMMANDS.REPO_GET_DIFF) {
          const req = readRequestArg<{ repoId: string; repoPath: string; requestId: string }>(args);
          return asIpcResult<T>({
            repoId: req.repoId,
            repoPath: req.repoPath,
            basis: 'Unstaged',
            stateVersion: mainSnap.stateVersion,
            indexVersion: mainSnap.indexVersion,
            requestId: req.requestId,
            kind: 'Text',
            isLarge: false,
            isBinary: false,
            isTruncated: false,
            totalLines: 1,
            chunkOffset: 0,
            chunkLimit: 200,
            hasMore: false,
            hunks: [],
            lines: [],
            metadata: null,
          });
        }
        if (command === IPC_COMMANDS.REPO_GET_AMEND_BASELINE) {
          return asIpcResult<T>({
            repoId: repoMain,
            stateVersion: mainSnap.stateVersion + 1,
            indexVersion: mainSnap.indexVersion,
            headOid,
            parentOids: [parentOid],
            subject: 'feat(ui): 校验本地时间展示',
            body: '已推送至远端的旧提交说明',
            isRootCommit: false,
            isMergeCommit: false,
            isPushedToUpstream: true,
            upstreamRef: 'refs/remotes/origin/main',
            canAmendMessageOnly: true,
          });
        }
        throw new Error(`未预期的 IPC 命令：${command}`);
      },
    };
    setIpcTransportAdapter(transport);

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const root = host.createHostRoot();
    let mounted: Record<string, unknown> | null = null;

    try {
      const ClientApp = await compileClientSvelteComponent<Record<string, unknown>>(
        'src/App.svelte',
        host.renderer,
      );
      mounted = mount(ClientApp, {
        target: root,
        renderer: host.renderer,
        props: { windowLabel: 'main', windowBridge: null },
      });
      await flushAsyncTicks(12);

      // 1. 打开含远端分叉差值的主仓
      await openRepoThroughToolbar(host, root, `/tmp/${repoMain}`);

      // P1-1：未配置 AI Key 时为单行极简态，Composer 采用固定底栏与 216px 保底高度
      const aiRoot = host.findByTestId(root, 'ai-controls-root')!;
      expect(aiRoot.getAttribute('data-ai-compact')).toBe('true');
      expect(host.findByTestId(root, 'ai-controls-unconfigured-hint')).not.toBeNull();
      expect(host.findByTestId(root, 'ai-controls-open-settings-button')).not.toBeNull();

      const splitBody = host.findByTestId(root, 'working-copy-split-body')!;
      expect(splitBody.getAttribute('style')).toContain('--working-copy-composer-min-height: 216px');
      expect(host.findByTestId(root, 'composer-scroll-body')).not.toBeNull();
      expect(host.findByTestId(root, 'composer-action-dock')).not.toBeNull();
      expect(host.findByTestId(root, 'composer-subject-input')).not.toBeNull();
      expect(host.findByTestId(root, 'composer-amend-checkbox')).not.toBeNull();
      expect(host.findByTestId(root, 'composer-commit-button')).not.toBeNull();

      // P1-2 & P2-03：含远端分叉（↑3 ↓1 分叉）下 1280px Working Copy 主工具栏元素完整存在，且分支按钮不重复渲染同步差值挤占宽度
      expect(layoutStore.viewportWidth).toBeGreaterThanOrEqual(1280);
      expect(host.findByTestId(root, 'toolbar-branch-ahead-behind')).toBeNull();
      expect(host.getTextContent(host.findByTestId(root, 'sync-ahead-count')!).trim()).toBe('↑3');
      expect(host.getTextContent(host.findByTestId(root, 'sync-behind-count')!).trim()).toBe('↓1');
      expect(host.findByTestId(root, 'sync-diverged-badge')).not.toBeNull();
      expect(host.findByTestId(root, 'toolbar-activity-toggle')).not.toBeNull();

      // P1-01（AI 预览 + Hook 诊断 + --no-verify 共存）：三类提示与可用提交按钮同时存在，表单自身具备溢出滚动保护且绝不与辅助面板重叠
      draftStore.setSubject('feat: 验证双辅助面板与 --no-verify 共存');
      draftStore.setNoVerify(true);
      draftStore.appendHookLog('pre-commit: 模拟 Hook 诊断输出');
      draftStore.beginAiStream({
        requestId: 'req-walk-dual-aux',
        operationId: 'op-walk-dual-aux',
        repoId: repoMain,
        indexVersion: mainSnap.indexVersion,
        draftRevision: draftStore.draftRevision,
      });
      draftStore.applyStreamFrame({
        kind: 'delta',
        requestId: 'req-walk-dual-aux',
        operationId: 'op-walk-dual-aux',
        seq: 1,
        chunk: 'feat: AI 建议标题\n\n详细变更说明',
      });
      flushSync();
      const sharedAuxContainer = host.findByTestId(root, 'composer-aux-panels');
      expect(sharedAuxContainer).not.toBeNull();
      expect(sharedAuxContainer!.querySelector('[data-testid="composer-ai-preview"]')).not.toBeNull();
      expect(sharedAuxContainer!.querySelector('[data-testid="composer-hook-panel"]')).not.toBeNull();
      expect(host.findByTestId(root, 'composer-no-verify-note')).not.toBeNull();
      expect(host.findByTestId(root, 'composer-subject-input')).not.toBeNull();
      expect(host.findByTestId(root, 'composer-amend-checkbox')).not.toBeNull();
      expect(host.findByTestId(root, 'composer-action-dock')).not.toBeNull();
      expect(host.findByTestId(root, 'composer-commit-button')).not.toBeNull();
      expect(host.findByTestId(root, 'composer-commit-scope-summary')).not.toBeNull();
      draftStore.setNoVerify(false);
      draftStore.dismissAiPreview();
      draftStore.clearHookLogs();
      flushSync();

      // P1-2 + P2-1 + P2-07：在 1280px 常规宽窗下切换 History 视图，验证 Ref 徽章、↑3 ↓1 分叉与提交时间本地化同屏完整
      host.dispatchEvent(host.findByTestId(root, 'shell-view-tab-history')!, 'click');
      await flushAsyncTicks(16);
      expect(layoutStore.viewportWidth).toBeGreaterThanOrEqual(1280);
      expect(host.findByTestId(root, 'history-active-ref-pill')).not.toBeNull();
      expect(host.getTextContent(host.findByTestId(root, 'sync-ahead-count')!).trim()).toBe('↑3');
      expect(host.getTextContent(host.findByTestId(root, 'sync-behind-count')!).trim()).toBe('↓1');
      expect(host.findByTestId(root, 'sync-diverged-badge')).not.toBeNull();
      expect(host.findByTestId(root, 'toolbar-activity-toggle')).not.toBeNull();

      const rowTime = host.findByTestId(root, 'commit-row-time')!;
      expect(host.getTextContent(rowTime).trim()).toBe(expectedLocalTime);
      expect(rowTime.getAttribute('datetime')).toBe(expectedIsoTime);

      // 点击提交行加载提交详情，验证 CommitDetails 同样按本地时区展示
      const commitRow = host.findByTestId(root, 'commit-list-row')!;
      host.dispatchEvent(commitRow, 'click');
      await flushAsyncTicks(16);

      const detailAuthor = host.findByTestId(root, 'commit-detail-author')!;
      const detailTime = detailAuthor.querySelector('time')!;
      expect(host.getTextContent(detailTime).trim()).toBe(expectedLocalTime);
      expect(detailTime.getAttribute('datetime')).toBe(expectedIsoTime);

      // 切回 Working Copy，验证 P1-02（Amend 已推送上游风险提示 + 仅修改说明双提示共存于 composer-scroll-body 内且与正文并存不重叠）
      host.dispatchEvent(host.findByTestId(root, 'shell-view-tab-working-copy')!, 'click');
      await flushAsyncTicks(8);
      repoStore.applySnapshot(
        {
          ...structuredClone(mainSnap),
          stateVersion: mainSnap.stateVersion + 1,
          files: [],
          allowedActions: {
            ...mainSnap.allowedActions,
            hasStagedChanges: false,
            canCommit: false,
          },
        },
        { generation: repoStore.selectionGeneration },
      );
      flushSync();
      const amendCheckbox = host.findByTestId(root, 'composer-amend-checkbox')!;
      amendCheckbox.checked = true;
      host.dispatchEvent(amendCheckbox, 'change');
      await flushAsyncTicks(12);
      const scrollBody = host.findByTestId(root, 'composer-scroll-body')!;
      expect(scrollBody.querySelector('[data-testid="composer-body-input"]')).not.toBeNull();
      expect(scrollBody.querySelector('[data-testid="composer-amend-pushed-warning"]')).not.toBeNull();
      expect(scrollBody.querySelector('[data-testid="composer-amend-message-only-note"]')).not.toBeNull();
      expect(host.findByTestId(root, 'composer-action-dock')).not.toBeNull();
      // 取消 Amend 恢复原状态
      amendCheckbox.checked = false;
      host.dispatchEvent(amendCheckbox, 'change');
      await flushAsyncTicks(8);

      // P1-3：切换至 900px 窄窗，核对侧栏 Working Copy 无无用 chevron-spacer 且 Fetch 时间与导航项完整存在
      layoutStore.setViewportWidth(MIN_WINDOW_WIDTH);
      flushSync();
      const wcItem = host.findByTestId(root, 'sidebar-item-working-copy')!;
      expect(wcItem.querySelector('.chevron-spacer')).toBeNull();
      expect(host.getTextContent(wcItem)).toContain('Working Copy');
      expect(host.findByTestId(root, 'sidebar-item-history')).not.toBeNull();
      expect(host.getTextContent(host.findByTestId(root, 'branches-last-fetch')!)).toContain(
        '分钟前 Fetch',
      );

      // P1-1（合并冲突横幅场景）：打开合并冲突仓，核对冲突横幅与 Composer 核心元素同时完好
      await openRepoThroughToolbar(host, root, `/tmp/${repoConflict}`);

      expect(host.findByTestId(root, 'status-banner-operation')).not.toBeNull();
      expect(host.findByTestId(root, 'composer-subject-input')).not.toBeNull();
      expect(host.findByTestId(root, 'composer-action-dock')).not.toBeNull();
      expect(host.findByTestId(root, 'composer-commit-button')).not.toBeNull();
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  }, 20_000);

  it('P2-2 & P2-3：分离头交互契约完好且从 Bookmarks 打开新窗仅展示单一提示横幅（内部操作提示正常）', async () => {
    vi.spyOn(Date, 'now').mockImplementation(() => logicalNowMs);
    const detachedOid = '37f69d51234567890abcdef1234567890abcdef1';
    const repoDetached = 'repo-walk-detached';
    const detachedSnap = makeSnapshot({
      repoId: repoDetached,
      worktreePath: `/tmp/${repoDetached}`,
      gitDirPath: `/tmp/${repoDetached}/.git`,
      stateVersion: 2,
      indexVersion: 1,
      headKind: 'Detached',
      headBranch: null,
      headOid: detachedOid,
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

    const bookmarksSnap: BookmarkStoreSnapshot = {
      schemaVersion: 1,
      folders: [],
      bookmarks: [
        {
          id: 'bm-walk-1',
          name: 'repo-a-main',
          worktreePath: '/tmp/turret-walk/repo-a-main',
          canonicalGitDirPath: '/tmp/turret-walk/repo-a-main/.git',
          folderId: null,
          sortOrder: 0,
          addedAtMs: 1_766_000_000_000,
          summary: {
            repoId: 'repo-a-main',
            headRef: 'refs/heads/main',
            ahead: 3,
            behind: 1,
            diverged: true,
            dirty: true,
            lastFetchTimestampMs: null,
          },
        },
        {
          id: 'bm-walk-2',
          name: 'repo-b-existing',
          worktreePath: '/tmp/turret-walk/repo-b-existing',
          canonicalGitDirPath: '/tmp/turret-walk/repo-b-existing/.git',
          folderId: null,
          sortOrder: 1,
          addedAtMs: 1_766_000_000_000,
          summary: {
            repoId: 'repo-b-existing',
            headRef: 'refs/heads/main',
            ahead: 0,
            behind: 0,
            diverged: false,
            dirty: false,
            lastFetchTimestampMs: null,
          },
        },
      ],
      recents: [],
    };

    let currentBookmarks = structuredClone(bookmarksSnap);

    const transport: IpcTransportAdapter = {
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        if (command === IPC_COMMANDS.APP_BOOTSTRAP) {
          return asIpcResult<T>(makeMockBootstrap());
        }
        if (command === IPC_COMMANDS.LAYOUT_LOAD) {
          const reqRepoId = readArgString(args, 'repoId');
          const rawKind = readArgString(args, 'windowKind');
          const windowKind: WindowKind = rawKind === 'bookmarks' ? 'bookmarks' : 'main';
          const layout: LayoutSnapshot = {
            ...structuredClone(DEFAULT_MAIN_LAYOUT),
            repoId: reqRepoId,
            windowKind,
          };
          return asIpcResult<T>(layout);
        }
        if (command === IPC_COMMANDS.LAYOUT_SAVE) {
          return asIpcResult<T>(undefined);
        }
        if (command === IPC_COMMANDS.BOOKMARKS_LIST) {
          return asIpcResult<T>(structuredClone(currentBookmarks));
        }
        if (command === IPC_COMMANDS.BOOKMARKS_MUTATE) {
          const req = readRequestArg<BookmarkMutationRequest>(args);
          if (req.kind === 'createFolder') {
            currentBookmarks = {
              ...currentBookmarks,
              folders: [
                ...currentBookmarks.folders,
                {
                  id: 'fld-walk-1',
                  name: req.name,
                  parentId: req.parentId ?? null,
                  sortOrder: 0,
                },
              ],
            };
          } else if (req.kind === 'addBookmark') {
            currentBookmarks = {
              ...currentBookmarks,
              bookmarks: [
                ...currentBookmarks.bookmarks,
                {
                  id: `bm-walk-init-${currentBookmarks.bookmarks.length + 1}`,
                  name: req.name,
                  worktreePath: req.worktreePath,
                  canonicalGitDirPath: `${req.worktreePath}/.git`,
                  folderId: req.folderId ?? null,
                  sortOrder: currentBookmarks.bookmarks.length,
                  addedAtMs: 1_766_000_000_000,
                  summary: null,
                },
              ],
            };
          }
          return asIpcResult<T>(structuredClone(currentBookmarks));
        }
        if (command === IPC_COMMANDS.REPO_INIT) {
          const req = readRequestArg<{ targetPath: string; defaultBranch?: string | null }>(args);
          const defaultBranch = req.defaultBranch ?? 'main';
          return asIpcResult<T>({
            repoId: 'repo-init-new',
            worktreePath: req.targetPath,
            gitDirPath: `${req.targetPath}/.git`,
            defaultBranch,
            snapshot: makeSnapshot({
              repoId: 'repo-init-new',
              worktreePath: req.targetPath,
              gitDirPath: `${req.targetPath}/.git`,
              headKind: 'Unborn',
              headBranch: defaultBranch,
              headOid: null,
            }),
          });
        }
        if (command === IPC_COMMANDS.ACTION_DISPATCH) {
          const actionId = readArgString(args, 'actionId') ?? '';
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
        if (command === IPC_COMMANDS.WINDOW_FOCUS_OR_OPEN_REPO) {
          const req = readRequestArg<WindowFocusRequest>(args);
          if (req.path.includes(repoDetached)) {
            const res: WindowFocusResponse = {
              outcome: 'OpenedNew',
              windowLabel: 'main',
              repoId: detachedSnap.repoId,
              canonicalWorktreePath: detachedSnap.worktreePath,
              canonicalGitDirPath: detachedSnap.gitDirPath,
              snapshot: structuredClone(detachedSnap),
            };
            return asIpcResult<T>(res);
          }
          if (req.path.includes('repo-b-existing')) {
            const res: WindowFocusResponse = {
              outcome: 'FocusedExisting',
              windowLabel: 'repo-window-2',
              repoId: 'repo-b-existing',
              canonicalWorktreePath: '/tmp/turret-walk/repo-b-existing',
              canonicalGitDirPath: '/tmp/turret-walk/repo-b-existing/.git',
              snapshot: null,
            };
            return asIpcResult<T>(res);
          }
          if (req.path.includes('repo-init-new')) {
            const res: WindowFocusResponse = {
              outcome: 'OpenedNew',
              windowLabel: 'repo-window-init-1',
              repoId: 'repo-init-new',
              canonicalWorktreePath: req.path,
              canonicalGitDirPath: `${req.path}/.git`,
              snapshot: null,
            };
            return asIpcResult<T>(res);
          }
          const res: WindowFocusResponse = {
            outcome: 'OpenedNew',
            windowLabel: 'repo-window-1',
            repoId: 'repo-a-main',
            canonicalWorktreePath: '/tmp/turret-walk/repo-a-main',
            canonicalGitDirPath: '/tmp/turret-walk/repo-a-main/.git',
            snapshot: null,
          };
          return asIpcResult<T>(res);
        }
        if (command === IPC_COMMANDS.REPO_LIST_REFS) {
          return asIpcResult<T>({
            repoId: repoDetached,
            stateVersion: detachedSnap.stateVersion,
            headRef: null,
            headOid: detachedOid,
            dirty: false,
            lastFetchTimestampMs: null,
            localBranches: [
              {
                fullName: 'refs/heads/main',
                shortName: 'main',
                kind: 'LocalBranch',
                targetOid: detachedOid,
                isHead: false,
                upstreamFullName: null,
                aheadBehind: null,
                remoteName: null,
              },
            ],
            remoteBranches: [],
            tags: [],
          });
        }
        throw new Error(`未预期的 IPC 命令：${command}`);
      },
    };
    setIpcTransportAdapter(transport);

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const root = host.createHostRoot();
    let mounted: Record<string, unknown> | null = null;

    try {
      const ClientApp = await compileClientSvelteComponent<Record<string, unknown>>(
        'src/App.svelte',
        host.renderer,
      );
      mounted = mount(ClientApp, {
        target: root,
        renderer: host.renderer,
        props: { windowLabel: 'main', windowBridge: null },
      });
      await flushAsyncTicks(12);

      // 1. P2-2 & P2-04：打开分离头仓库，核对顶栏与侧栏直接可见 7 位短哈希（完整说明在 title/aria-label），且侧栏「建分支」按钮可打开新建分支对话框
      await openRepoThroughToolbar(host, root, `/tmp/${repoDetached}`);

      const toolbarHeadBadge = host.findByTestId(root, 'toolbar-head-badge')!;
      expect(toolbarHeadBadge.getAttribute('data-head-kind')).toBe('Detached');
      expect(host.getTextContent(toolbarHeadBadge)).toContain('分离头');
      expect(host.getTextContent(toolbarHeadBadge)).toContain('37f69d5');
      expect(host.getTextContent(toolbarHeadBadge)).not.toContain('Detached @');
      expect(toolbarHeadBadge.getAttribute('title')).toContain('Detached @ 37f69d5');
      expect(host.findByTestId(root, 'status-banner-detached')).not.toBeNull();
      expect(host.findByTestId(root, 'status-banner-create-branch')).not.toBeNull();
      const sidebarDetached = host.findByTestId(root, 'sidebar-detached-head')!;
      expect(sidebarDetached).not.toBeNull();
      expect(
        host.getTextContent(host.findByTestId(root, 'sidebar-detached-head-label')!).trim(),
      ).toBe('37f69d5');
      expect(sidebarDetached.getAttribute('aria-label')).toContain('Detached HEAD @ 37f69d5');

      // 点击侧栏「建分支」按钮应正常拉起新建分支对话框（兼容既有契约）
      const sidebarCreateBtn = host.findByTestId(root, 'sidebar-detached-head-create-branch')!;
      host.dispatchEvent(sidebarCreateBtn, 'click');
      await flushAsyncTicks(6);
      expect(host.findByTestId(root, 'new-branch-dialog')).not.toBeNull();
      const cancelCreateBtn = host.findByTestId(root, 'new-branch-cancel-btn');
      expect(cancelCreateBtn).not.toBeNull();
      host.dispatchEvent(cancelCreateBtn!, 'click');
      await flushAsyncTicks(6);

      // P1-1（分离头横幅场景）：标题输入与贴底提交操作栏完整存在
      expect(host.findByTestId(root, 'composer-subject-input')).not.toBeNull();
      expect(host.findByTestId(root, 'composer-action-dock')).not.toBeNull();

      // 2. P2-3：切换到 Bookmarks 视图，点击打开新窗（OpenedNew）-> 仅顶栏 shell-notice-bar 显示一条横幅，面板内无重复横幅
      host.dispatchEvent(host.findByTestId(root, 'shell-view-tab-bookmarks')!, 'click');
      await flushAsyncTicks(14);

      const openBm1Btn = host.findByTestId(root, 'bookmark-open-bm-walk-1')!;
      host.dispatchEvent(openBm1Btn, 'click');
      await flushAsyncTicks(14);

      const shellNoticeAfterNew = host.findByTestId(root, 'shell-notice-bar');
      expect(shellNoticeAfterNew).not.toBeNull();
      expect(host.getTextContent(shellNoticeAfterNew!)).toContain('repo-window-1');
      // 严禁在 Bookmarks 面板内同时渲染第二条重复蓝色提示横幅
      expect(host.findByTestId(root, 'bookmarks-notice-banner')).toBeNull();

      // 3. 点击聚焦已有窗口（FocusedExisting）-> 同样仅顶栏显示一条提示横幅，面板内不重复
      const openBm2Btn = host.findByTestId(root, 'bookmark-open-bm-walk-2')!;
      host.dispatchEvent(openBm2Btn, 'click');
      await flushAsyncTicks(14);

      const shellNoticeAfterFocus = host.findByTestId(root, 'shell-notice-bar');
      expect(shellNoticeAfterFocus).not.toBeNull();
      expect(host.getTextContent(shellNoticeAfterFocus!)).toContain('repo-window-2');
      expect(host.findByTestId(root, 'bookmarks-notice-banner')).toBeNull();

      // 4. 在 Bookmarks 视图内执行「新建文件夹」（面板内部操作）-> Bookmarks 面板内提示横幅正常展示
      host.dispatchEvent(host.findByTestId(root, 'bookmarks-toggle-folder-btn')!, 'click');
      flushSync();
      const folderInput = host.findByTestId(root, 'bookmarks-folder-name-input')!;
      folderInput.value = '核心仓库';
      host.dispatchEvent(folderInput, 'input');
      const folderForm = host.findByTestId(root, 'bookmarks-folder-form')!;
      host.dispatchEvent(folderForm, 'submit', { preventDefault: () => {} });
      await flushAsyncTicks(12);

      const internalNotice = host.findByTestId(root, 'bookmarks-notice-banner');
      expect(internalNotice).not.toBeNull();
      expect(host.getTextContent(internalNotice!)).toContain('核心仓库');

      // 5. P2-06 & P2-10：在 Bookmarks 视图执行「初始化新仓库」（含尾随空格路径 + 分支名含错误/冲突关键词）并自动开窗 -> 顶栏单一横幅保持 success 且完整保留路径与默认分支
      for (const testCase of [
        { path: '/tmp/turret-walk/repo-init-new ', branch: '修复错误' },
        { path: '/tmp/turret-walk/repo-init-new ', branch: '解决冲突' },
      ]) {
        host.dispatchEvent(host.findByTestId(root, 'bookmarks-toggle-init-btn')!, 'click');
        flushSync();
        const initPathInput = host.findByTestId(root, 'bookmarks-init-path-input')!;
        initPathInput.value = testCase.path;
        host.dispatchEvent(initPathInput, 'input');
        const initBranchInput = host.findByTestId(root, 'bookmarks-init-branch-input')!;
        initBranchInput.value = testCase.branch;
        host.dispatchEvent(initBranchInput, 'input');
        const initForm = host.findByTestId(root, 'bookmarks-init-form')!;
        host.dispatchEvent(initForm, 'submit', { preventDefault: () => {} });
        await flushAsyncTicks(16);

        const shellNoticeAfterInit = host.findByTestId(root, 'shell-notice-bar');
        expect(shellNoticeAfterInit).not.toBeNull();
        expect(shellNoticeAfterInit!.getAttribute('data-notice-level')).toBe('success');
        expect(shellNoticeAfterInit!.getAttribute('data-notice-category')).toBe('success');
        expect(host.getTextContent(shellNoticeAfterInit!)).toContain(`默认分支 ${testCase.branch}`);
        expect(host.getTextContent(shellNoticeAfterInit!)).toContain('repo-window-init-1');
        expect(host.findByTestId(root, 'bookmarks-notice-banner')).toBeNull();
      }
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  }, 20_000);

  it('P2-R4-04 / P2-05 / P2-06：静态 CSS 约束检查与第三/四/五轮全部 15 类内存故障样本及高度约束退化反向校验', async () => {
    const {
      checkAiControlsStaticCssConstraints,
      checkComposerStaticCssConstraints,
      checkDetachedHeadStaticCssConstraints,
      checkToolbarStaticCssConstraints,
    } = await import('../unit/layout-css-verifier');

    const rootDir = path.resolve(import.meta.dirname, '../..');
    const appCss = fs.readFileSync(path.join(rootDir, 'src/app.css'), 'utf8');
    const appSvelteSrc = fs.readFileSync(path.join(rootDir, 'src/App.svelte'), 'utf8');
    const splitSrc = fs.readFileSync(
      path.join(rootDir, 'src/components/working-copy/WorkingCopySplit.svelte'),
      'utf8',
    );
    const composerSrc = fs.readFileSync(
      path.join(rootDir, 'src/components/working-copy/Composer.svelte'),
      'utf8',
    );
    const formFieldsSrc = fs.readFileSync(
      path.join(rootDir, 'src/components/working-copy/ComposerFormFields.svelte'),
      'utf8',
    );
    const aiControlsSrc = fs.readFileSync(
      path.join(rootDir, 'src/components/working-copy/AiControls.svelte'),
      'utf8',
    );
    const toolbarSrc = fs.readFileSync(
      path.join(rootDir, 'src/components/toolbar/Toolbar.svelte'),
      'utf8',
    );
    const repoSummarySrc = fs.readFileSync(
      path.join(rootDir, 'src/components/toolbar/ToolbarRepoSummary.svelte'),
      'utf8',
    );
    const actionGroupSrc = fs.readFileSync(
      path.join(rootDir, 'src/components/toolbar/ToolbarActionGroup.svelte'),
      'utf8',
    );
    const pullSplitSrc = fs.readFileSync(
      path.join(rootDir, 'src/components/toolbar/SyncPullSplitButton.svelte'),
      'utf8',
    );
    const pushSrc = fs.readFileSync(
      path.join(rootDir, 'src/components/toolbar/Push.svelte'),
      'utf8',
    );
    const activityToggleSrc = fs.readFileSync(
      path.join(rootDir, 'src/components/toolbar/ToolbarActivityToggle.svelte'),
      'utf8',
    );
    const detachedHeadSrc = fs.readFileSync(
      path.join(rootDir, 'src/components/sidebar/SidebarDetachedHead.svelte'),
      'utf8',
    );

    // 1. 静态 CSS 约束基线（明确仅校验真实样式表声明与层叠计算结果，不替代真实 WebView 像素排版与命中实测）
    expect(
      checkComposerStaticCssConstraints({
        appCss,
        composerSrc,
        formFieldsSrc,
        splitSrc,
        appSvelteSrc,
        viewportWidth: 900,
      }).passed,
    ).toBe(true);
    expect(
      checkComposerStaticCssConstraints({
        appCss,
        composerSrc,
        formFieldsSrc,
        splitSrc,
        appSvelteSrc,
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
        viewportWidth: 1280,
      }).passed,
    ).toBe(true);
    expect(
      checkDetachedHeadStaticCssConstraints({
        appCss,
        detachedHeadSrc,
        viewportWidth: 1280,
        sidebarWidth: 160,
      }).passed,
    ).toBe(true);
    expect(
      checkAiControlsStaticCssConstraints({
        appCss,
        aiControlsSrc,
        appSvelteSrc,
        viewportWidth: 900,
      }).passed,
    ).toBe(true);

    // 2. 第三轮 3 类原始故障样本（全部在内存中注入，绝不写仓库文件）
    const narrowStart = appCss.indexOf('@media (max-width: 960px)');
    const faultR3AuxZero =
      appCss.slice(0, narrowStart) +
      appCss
        .slice(narrowStart)
        .replace(/--wc-composer-aux-min-height:\s*[^;]+;/, '--wc-composer-aux-min-height: 0;')
        .replace(/--wc-composer-aux-max-height:\s*[^;]+;/, '--wc-composer-aux-max-height: 0;');
    expect(
      checkComposerStaticCssConstraints({
        appCss: faultR3AuxZero,
        composerSrc,
        formFieldsSrc,
        viewportWidth: 900,
      }).passed,
    ).toBe(false);

    const faultR3Toolbar1400 = actionGroupSrc.replace(
      '</style>',
      '\n  .toolbar-action-group { width: 1400px; }\n</style>',
    );
    expect(
      checkToolbarStaticCssConstraints({
        appCss,
        toolbarSrc,
        repoSummarySrc,
        actionGroupSrc: faultR3Toolbar1400,
        pullSplitSrc,
        pushSrc,
        activityToggleSrc,
        viewportWidth: 1280,
      }).passed,
    ).toBe(false);

    const faultR3DetachedHidden = detachedHeadSrc.replace(
      '</style>',
      '\n  .detached-head-label { display: none; }\n</style>',
    );
    expect(
      checkDetachedHeadStaticCssConstraints({
        appCss,
        detachedHeadSrc: faultR3DetachedHidden,
        viewportWidth: 1280,
        sidebarWidth: 160,
      }).passed,
    ).toBe(false);

    // 3. 第四轮 7 类等效故障样本（全部在内存中注入，验证完整选择器/特异性/属性/继承/双轴规则不可绕过）
    // ① 窄窗下 .composer-root .composer-aux-panels 最小及最大高度均改为 0
    const faultR4AuxDescendant = composerSrc.replace(
      '</style>',
      '\n  @media (max-width: 960px) { .composer-root .composer-aux-panels { min-height: 0; max-height: 0; } }\n</style>',
    );
    expect(
      checkComposerStaticCssConstraints({
        appCss,
        composerSrc: faultR4AuxDescendant,
        formFieldsSrc,
        viewportWidth: 900,
      }).passed,
    ).toBe(false);

    // ② .toolbar-action-group[role="toolbar"] 宽度及最小宽度 1400px
    const faultR4ToolbarAttr = actionGroupSrc.replace(
      '</style>',
      '\n  .toolbar-action-group[role="toolbar"] { width: 1400px; min-width: 1400px; }\n</style>',
    );
    expect(
      checkToolbarStaticCssConstraints({
        appCss,
        toolbarSrc,
        repoSummarySrc,
        actionGroupSrc: faultR4ToolbarAttr,
        pullSplitSrc,
        pushSrc,
        activityToggleSrc,
        viewportWidth: 1280,
      }).passed,
    ).toBe(false);

    // ③ .detached-head-trigger .detached-head-label 设置 display:none
    const faultR4DetachedDescendant = detachedHeadSrc.replace(
      '</style>',
      '\n  .detached-head-trigger .detached-head-label { display: none; }\n</style>',
    );
    expect(
      checkDetachedHeadStaticCssConstraints({
        appCss,
        detachedHeadSrc: faultR4DetachedDescendant,
        viewportWidth: 1280,
        sidebarWidth: 160,
      }).passed,
    ).toBe(false);

    // ④ .composer-action-dock 设置 display:none
    const faultR4DockDisplayNone = formFieldsSrc.replace(
      '</style>',
      '\n  .composer-action-dock { display: none; }\n</style>',
    );
    expect(
      checkComposerStaticCssConstraints({
        appCss,
        composerSrc,
        formFieldsSrc: faultR4DockDisplayNone,
        viewportWidth: 1280,
      }).passed,
    ).toBe(false);

    // ⑤ .composer-action-dock 设置 pointer-events:none
    const faultR4DockPointerNone = formFieldsSrc.replace(
      '</style>',
      '\n  .composer-action-dock { pointer-events: none; }\n</style>',
    );
    expect(
      checkComposerStaticCssConstraints({
        appCss,
        composerSrc,
        formFieldsSrc: faultR4DockPointerNone,
        viewportWidth: 1280,
      }).passed,
    ).toBe(false);

    // ⑥ .ai-hint-row 设置 display:none
    const faultR4AiHintDisplayNone = aiControlsSrc.replace(
      '</style>',
      '\n  .ai-hint-row { display: none; }\n</style>',
    );
    expect(
      checkAiControlsStaticCssConstraints({
        appCss,
        aiControlsSrc: faultR4AiHintDisplayNone,
        appSvelteSrc,
        viewportWidth: 900,
      }).passed,
    ).toBe(false);

    // ⑦ 短哈希设置 max-width:1px; overflow:hidden
    const faultR4DetachedClip = detachedHeadSrc.replace(
      '</style>',
      '\n  .detached-head-label { max-width: 1px; overflow: hidden; }\n</style>',
    );
    expect(
      checkDetachedHeadStaticCssConstraints({
        appCss,
        detachedHeadSrc: faultR4DetachedClip,
        viewportWidth: 1280,
        sidebarWidth: 160,
      }).passed,
    ).toBe(false);

    // 4. 第五轮 5 类扩展 CSS 故障样本（全部在内存中注入，核验真实 SSR DOM 节点关系、属性、命名容器宽度与完整祖先链，P2-05）
    // (1) .detached-head-badges + .detached-head-label { display: none; }
    const faultR5DetachedSibling = detachedHeadSrc.replace(
      '</style>',
      '\n  .detached-head-badges + .detached-head-label { display: none; }\n</style>',
    );
    expect(
      checkDetachedHeadStaticCssConstraints({
        appCss,
        detachedHeadSrc: faultR5DetachedSibling,
        viewportWidth: 1280,
        sidebarWidth: 160,
      }).passed,
    ).toBe(false);

    // (2) .ai-controls[data-cancel-phase="cancel_failed"] .ai-hint-row { display: none; }
    const faultR5AiCancelPhase = aiControlsSrc.replace(
      '</style>',
      '\n  .ai-controls[data-cancel-phase="cancel_failed"] .ai-hint-row { display: none; }\n</style>',
    );
    expect(
      checkAiControlsStaticCssConstraints({
        appCss,
        aiControlsSrc: faultR5AiCancelPhase,
        appSvelteSrc,
        viewportWidth: 900,
      }).passed,
    ).toBe(false);

    // (3) .activity-toggle-btn { width: 1400px; min-width: 1400px; }
    const faultR5ActivityBtnWide = activityToggleSrc.replace(
      '</style>',
      '\n  .activity-toggle-btn { width: 1400px; min-width: 1400px; }\n</style>',
    );
    expect(
      checkToolbarStaticCssConstraints({
        appCss,
        toolbarSrc,
        repoSummarySrc,
        actionGroupSrc,
        pullSplitSrc,
        pushSrc,
        activityToggleSrc: faultR5ActivityBtnWide,
        viewportWidth: 1280,
      }).passed,
    ).toBe(false);

    // (4) .composer-slot { display: none; }
    const faultR5ComposerSlotHidden = appSvelteSrc.replace(
      '</style>',
      '\n  .composer-slot { display: none; }\n</style>',
    );
    expect(
      checkComposerStaticCssConstraints({
        appCss,
        composerSrc,
        formFieldsSrc,
        splitSrc,
        appSvelteSrc: faultR5ComposerSlotHidden,
        viewportWidth: 1280,
      }).passed,
    ).toBe(false);

    // (5) @container wc-ai-controls (max-width: 380px) 内隐藏重试行（同时覆盖 app.css 全局容器查询与 AiControls.svelte 组件内容器查询）
    const faultR5AiContainerHideRetryCss = `${appCss}\n@container wc-ai-controls (max-width: 380px) { [data-testid="ai-controls-root"][data-cancel-phase="cancel_failed"] [data-testid="ai-controls-cancel-error"] { display: none; } }\n`;
    expect(
      checkAiControlsStaticCssConstraints({
        appCss: faultR5AiContainerHideRetryCss,
        aiControlsSrc,
        appSvelteSrc,
        viewportWidth: 900,
      }).passed,
    ).toBe(false);

    const faultR5AiContainerHideRetryScoped = aiControlsSrc.replace(
      '</style>',
      '\n  @container wc-ai-controls (max-width: 380px) { .ai-hint-row { display: none; } }\n</style>',
    );
    expect(
      checkAiControlsStaticCssConstraints({
        appCss,
        aiControlsSrc: faultR5AiContainerHideRetryScoped,
        appSvelteSrc,
        viewportWidth: 900,
      }).passed,
    ).toBe(false);

    // 5. P2-06 高度约束退化反向样本：辅助区 max-height: none / 0 与正文滚动区 min-height: 0 均必检出
    const faultP206AuxNoneCss = appCss.replace(
      /--wc-composer-aux-max-height:\s*[^;]+;/,
      '--wc-composer-aux-max-height: none;',
    );
    expect(
      checkComposerStaticCssConstraints({
        appCss: faultP206AuxNoneCss,
        composerSrc,
        formFieldsSrc,
        splitSrc,
        appSvelteSrc,
        viewportWidth: 1280,
      }).passed,
    ).toBe(false);

    const faultP206ScrollBodyZero = formFieldsSrc.replace(
      '</style>',
      '\n  .composer-scroll-body { min-height: 0; max-height: 0; }\n</style>',
    );
    expect(
      checkComposerStaticCssConstraints({
        appCss,
        composerSrc,
        formFieldsSrc: faultP206ScrollBodyZero,
        splitSrc,
        appSvelteSrc,
        viewportWidth: 1280,
      }).passed,
    ).toBe(false);

    // 6. 额外层叠能力校验：前置 !important、逗号分组选择器与 :not(...) 伪类均正确生效
    const faultImportantAndGrouping = formFieldsSrc.replace(
      '<style>',
      '<style>\n  .unrelated-probe, .composer-action-dock:not(.disabled-flag) { pointer-events: none !important; }\n',
    );
    const importantCheck = checkComposerStaticCssConstraints({
      appCss,
      composerSrc,
      formFieldsSrc: faultImportantAndGrouping,
      splitSrc,
      appSvelteSrc,
      viewportWidth: 1280,
    });
    expect(importantCheck.actionDockInteractive).toBe(false);
    expect(importantCheck.commitButtonInteractive).toBe(false);
    expect(importantCheck.passed).toBe(false);
  });
});
