// 12B.3 纯前端回归测试：Hunk 局部操作（c01/c02/c03）、工作副本文件右键菜单（c04）与第 2 轮全部 P1/P2 修复回归
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import type * as SvelteStoreNamespace from 'svelte/store';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { render } from 'svelte/server';
import {
  IPC_COMMANDS,
  emitLocalIpcEvent,
  setIpcTransportAdapter,
  validateAppendGitignoreRequest,
  validateApplyHunkRequest,
  validateDiscardFilesRequest,
  type AppendGitignoreRequest,
  type AppendGitignoreResponse,
  type ApplyHunkRequest,
  type CommandError,
  type DiffBasis,
  type DiffLine,
  type DiffRequest,
  type DiffResponse,
  type DiscardFilesRequest,
  type DiscardFilesResponse,
  type FileStatusEntry,
  type HunkAction,
  type IpcTransportAdapter,
  type PrepareDiscardFilesRequest,
  type PrepareDiscardFilesResponse,
  type RefTreeSnapshot,
  type RepoSnapshot,
  type SyncOperationResponse,
} from '$lib/ipc';
import { repoStore } from '$stores/repo.svelte';
import { draftStore } from '$stores/draft.svelte';
import { handleGlobalContextMenu, shouldAllowContextMenu } from '../../src/main';
import HunkActions from '../../src/components/diff-viewer/HunkActions.svelte';
import {
  IGNORE_WHITESPACE_HUNK_BLOCK_MESSAGE,
  buildHunkActionItems,
  buildValidatedApplyHunkRequest,
  classifyHunkApplyError,
  classifyHunkErrorNature,
  evaluateHunkCapabilitiesForDiff,
  executeHunkActionSafely,
  resolveHunkActionsForBasis,
  type HunkHeaderTarget,
} from '../../src/components/diff-viewer/hunkActionsModel';
import type { DiffViewerSplitSlotContext } from '../../src/components/diff-viewer/diffViewerModel';
import { createDiffViewerController } from '../../src/components/diff-viewer/diffViewerController';
import FileMenu from '../../src/components/working-copy/FileMenu.svelte';
import {
  buildFileContextMenuModel,
  buildFileDiscardTargetViews,
  buildFileEntryDiscardFingerprints,
  computeFileMenuPosition,
  copyFilePathToClipboard,
  formatAppendGitignoreResponseFeedback,
  formatDiscardFilesResponseFeedback,
  resolveFileMenuCopyPaths,
  validatePreparedDiscardConsistency,
} from '../../src/components/working-copy/fileMenuModel';
import {
  TRACKED_FILE_IGNORE_NOTICE,
  buildAppendGitignoreRequestForEntry,
  buildGitignoreRuleForPlatform,
  escapeGitignoreLiteral,
  evaluateIgnoreRuleOptions,
  isIndexDeletedWithUntrackedWorktree,
  isTrackedFileEntry,
  isWorktreeUntrackedEntry,
} from '../../src/components/working-copy/gitignoreRuleModel';
import {
  formatDiscardCommandErrorFeedback,
  formatIgnoreCommandErrorFeedback,
  isDiscardStaleOrExpiredError,
  runAppendGitignoreAction,
  runConfirmDiscardStep,
  runOpenFileInEditorAction,
  runPrepareDiscardStep,
} from '../../src/components/working-copy/fileMenuController';
import { createWorkingCopyM12Operations } from '../../src/app/working-copy-m12-operations';
import { createRepoOperationState } from '../../src/app/repo-operation-state.svelte';
import { createShellViewState } from '../../src/app/shell-view-state.svelte';
import { createShellDerivedState } from '../../src/app/shell-derived.svelte';
import { createShellSlotBindings } from '../../src/app/shell-slot-bindings';
import { createRepoWriteOperations } from '../../src/app/repo-write-operations';
import { createRepoSnapshotController } from '../../src/app/repo-snapshot-controller';
import { createAiActivityCoordinator } from '../../src/app/ai-activity-coordinator';
import { createRefsLoader } from '../../src/app/refs-loader';
import { createShellRepoPipeline } from '../../src/app/shell-repo-pipeline';
import { createShellSyncOperations } from '../../src/app/sync-operations-bundle';
import { createSyncOperationChannel } from '../../src/app/sync-stream-channel';
import { createNativeMenuSynchronizer } from '../../src/app/shell-runtime-effects';
import { buildNativeMenuSyncPayload } from '../../src/app/native-menu-sync';
import { createKeyboardFocusController } from '../../src/app/keyboard-focus-controller';
import { buildShellActionEffects } from '../../src/app/shell-action-registration';
import { createToolbarController } from '../../src/components/toolbar/Toolbar.controller';
import { isToolbarActionAllowedByHost } from '../../src/components/toolbar/Toolbar.host';
import {
  APP_SHELL_DELIVERED_ACTION_IDS,
  APP_SHELL_DELIVERED_WAVES,
  APP_SHELL_NATIVE_MENU_ACTION_IDS,
} from '../../src/app/shell-constants';
import { createFocusStore } from '$stores/focus.svelte';
import { actionsStore } from '$stores/actions.svelte';
import type { ActivityController } from '../../src/app/activity-types';
import type { ActivityControllerState } from '../../src/components/toolbar/Activity.types';
import type { AppAiConfigController } from '../../src/app/ai-config';
import type { ShellRepoPipeline } from '../../src/app/shell-repo-pipeline';
import type { ShellNavigation, ShellBookmarkCloneWorkflow } from '../../src/app/shell-workspace-interactions';
import type { ShellBranchOperations } from '../../src/app/branch-operations-bundle';
import type { ShellSyncOperations } from '../../src/app/sync-operations-bundle';
import { getStageablePaths, getUnstageablePaths } from '../../src/components/working-copy/fileListTree';
import type { DiffSelectionTarget } from '../../src/components/diff-viewer/diffViewerModel';
import {
  REPO_ROOT,
  compileClientSvelteComponent,
  createInMemorySvelteRenderer,
  flushMicrotasks,
  flushSync,
  mount,
  unmount,
} from '../ui/a-shared';

const svelteStoreClientUrl = pathToFileURL(
  fs.realpathSync(
    path.resolve(
      path.dirname(fileURLToPath(import.meta.url)),
      '../../node_modules/svelte/src/store/index-client.js',
    ),
  ),
).href;
const { fromStore, writable }: typeof SvelteStoreNamespace = await import(
  svelteStoreClientUrl
);

type InMemoryHost = ReturnType<typeof createInMemorySvelteRenderer>;
type InMemoryRootNode = ReturnType<InMemoryHost['createHostRoot']>;
type InMemoryElement = NonNullable<ReturnType<InMemoryHost['findByTestId']>>;

const TEST_SHA256 = `sha256:${'a'.repeat(64)}`;
const TEST_PREP_TOKEN = 'prep-0123456789abcdef0123456789abcdef-1-1';

function createDeferred<T>() {
  let resolve!: (value: T | PromiseLike<T>) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

function makeLine(
  kind: DiffLine['kind'],
  content: string,
  oldLineNumber: number | null,
  newLineNumber: number | null,
  hunkId = 'hunk-0',
): DiffLine {
  return { kind, content, oldLineNumber, newLineNumber, hunkId };
}

function makeTwoHunkLines(): DiffLine[] {
  return [
    makeLine('Context', 'const a = 1;', 1, 1, 'hunk-0'),
    makeLine('Deletion', 'const b = 2;', 2, null, 'hunk-0'),
    makeLine('Addition', 'const b = 20;', null, 2, 'hunk-0'),
    makeLine('Addition', 'const c = 30;', null, 3, 'hunk-0'),
    makeLine('Context', 'const d = 4;', 3, 4, 'hunk-0'),
    makeLine('Context', 'const x = 10;', 20, 21, 'hunk-1'),
    makeLine('Deletion', 'const y = 20;', 21, null, 'hunk-1'),
    makeLine('Addition', 'const y = 200;', null, 22, 'hunk-1'),
    makeLine('Context', 'export { a, b, c, d, x, y };', 22, 23, 'hunk-1'),
  ];
}

function makeTextDiff(overrides: Partial<DiffResponse> = {}): DiffResponse {
  const lines = overrides.lines ?? [
    makeLine('Context', 'const a = 1;', 1, 1, 'hunk-0'),
    makeLine('Deletion', 'const b = 2;', 2, null, 'hunk-0'),
    makeLine('Addition', 'const b = 20;', null, 2, 'hunk-0'),
    makeLine('Addition', 'const c = 30;', null, 3, 'hunk-0'),
    makeLine('Context', 'export { a, b, c };', 3, 4, 'hunk-0'),
  ];
  const hunk0Lines = lines.filter((item) => item.hunkId === 'hunk-0');
  const hunk1Lines = lines.filter((item) => item.hunkId === 'hunk-1');
  const defaultChunks =
    hunk1Lines.length > 0
      ? [
          {
            hunkId: 'hunk-0',
            hunkIndex: 0,
            chunkIndex: 0,
            totalChunks: 1,
            offsetLines: 0,
            offsetBytes: 0,
            lineCount: hunk0Lines.length,
            byteSize: hunk0Lines.reduce((s, l) => s + l.content.length + 1, 0),
          },
          {
            hunkId: 'hunk-1',
            hunkIndex: 1,
            chunkIndex: 0,
            totalChunks: 1,
            offsetLines: 0,
            offsetBytes: hunk0Lines.reduce((s, l) => s + l.content.length + 1, 0),
            lineCount: hunk1Lines.length,
            byteSize: hunk1Lines.reduce((s, l) => s + l.content.length + 1, 0),
          },
        ]
      : [
          {
            hunkId: 'hunk-0',
            hunkIndex: 0,
            chunkIndex: 0,
            totalChunks: 1,
            offsetLines: 0,
            offsetBytes: 0,
            lineCount: lines.length,
            byteSize: lines.reduce((s, l) => s + l.content.length + 1, 0),
          },
        ];

  return {
    repoId: overrides.repoId ?? 'repo-12b3',
    repoPath: overrides.repoPath ?? 'src/demo.ts',
    displayPath: overrides.displayPath ?? overrides.repoPath ?? 'src/demo.ts',
    oldPath: overrides.oldPath !== undefined ? overrides.oldPath : null,
    newPath: overrides.newPath !== undefined ? overrides.newPath : null,
    oldMode: overrides.oldMode !== undefined ? overrides.oldMode : '100644',
    newMode: overrides.newMode !== undefined ? overrides.newMode : '100644',
    basis: overrides.basis ?? 'Unstaged',
    kind: overrides.kind ?? 'Text',
    ignoreWhitespace: overrides.ignoreWhitespace ?? false,
    stateVersion: overrides.stateVersion ?? 3,
    indexVersion: overrides.indexVersion ?? 2,
    requestId: overrides.requestId ?? 'req-12b3-1',
    sourceFingerprint:
      overrides.sourceFingerprint !== undefined
        ? overrides.sourceFingerprint
        : 'sha256:fp-12b3-v1',
    commitOid: overrides.commitOid ?? null,
    parentOid: overrides.parentOid ?? null,
    hunkCount: overrides.hunkCount ?? defaultChunks.length,
    totalLines: overrides.totalLines ?? lines.length,
    totalBytes:
      overrides.totalBytes ??
      lines.reduce((sum, item) => sum + item.content.length + 1, 0),
    maxLineChars:
      overrides.maxLineChars ??
      lines.reduce((max, item) => Math.max(max, item.content.length), 0),
    summaryOnly: overrides.summaryOnly ?? false,
    truncatedReasons: overrides.truncatedReasons ?? [],
    chunkIndex: overrides.chunkIndex ?? 0,
    totalChunks: overrides.totalChunks ?? 1,
    offsetLines: overrides.offsetLines ?? 0,
    offsetBytes: overrides.offsetBytes ?? 0,
    chunks: overrides.chunks ?? defaultChunks,
    lines,
    contentText: overrides.contentText ?? null,
    imageDiff: overrides.imageDiff ?? null,
  };
}

function makeFileEntry(overrides: Partial<FileStatusEntry> = {}): FileStatusEntry {
  const repoPath = overrides.repoPath ?? 'src/app.ts';
  return {
    repoPath,
    displayPath: overrides.displayPath ?? repoPath,
    indexStatus: overrides.indexStatus ?? 'Unmodified',
    worktreeStatus: overrides.worktreeStatus ?? 'Modified',
    oldPath: overrides.oldPath ?? null,
    isConflicted: overrides.isConflicted ?? false,
  };
}

function makeSnapshot(overrides: Partial<RepoSnapshot> = {}): RepoSnapshot {
  return {
    repoId: overrides.repoId ?? 'repo-12b3',
    worktreePath: overrides.worktreePath ?? '/workspace/turret-demo',
    gitDirPath: overrides.gitDirPath ?? '/workspace/turret-demo/.git',
    stateVersion: overrides.stateVersion ?? 4,
    indexVersion: overrides.indexVersion ?? 3,
    headKind: overrides.headKind ?? 'Normal',
    headBranch: overrides.headBranch ?? 'main',
    headOid: overrides.headOid ?? 'a'.repeat(40),
    operationKind: overrides.operationKind ?? 'None',
    operationStep: overrides.operationStep ?? null,
    operationTotal: overrides.operationTotal ?? null,
    conflictCount: overrides.conflictCount ?? 0,
    conflictedPaths: overrides.conflictedPaths ?? [],
    files: overrides.files ?? [makeFileEntry()],
    allowedActions: overrides.allowedActions ?? {
      hasStagedChanges: true,
      canCommit: true,
      canStage: true,
      canUnstage: true,
      canContinueOperation: false,
      canSkipOperation: false,
      canAbortOperation: false,
      canCreateBranchAtHead: false,
    },
  };
}

function collectByTestId(
  node: InMemoryRootNode | InMemoryElement,
  testId: string,
  acc: InMemoryElement[] = [],
): InMemoryElement[] {
  if (node.kind === 'element' && node.getAttribute('data-testid') === testId) {
    acc.push(node);
  }
  for (const child of node.children) {
    if (child.kind === 'element') {
      collectByTestId(child, testId, acc);
    }
  }
  return acc;
}

function collectAllElements(
  node: InMemoryRootNode | InMemoryElement,
  acc: InMemoryElement[] = [],
): InMemoryElement[] {
  if (node.kind === 'element') {
    acc.push(node);
  }
  for (const child of node.children) {
    if (child.kind === 'element') {
      collectAllElements(child, acc);
    }
  }
  return acc;
}

function readNodeText(node: InMemoryRootNode | InMemoryElement): string {
  const parts: string[] = [];
  const visit = (cur: {
    kind: string;
    text?: string;
    children?: Array<{ kind: string; text?: string; children?: unknown[] }>;
  }): void => {
    if (cur.kind === 'text' && typeof cur.text === 'string') {
      parts.push(cur.text);
    }
    if (Array.isArray(cur.children)) {
      for (const child of cur.children) {
        visit(child as typeof cur);
      }
    }
  };
  visit(node);
  return parts.join('');
}

function makeRecordingActivityController() {
  let seq = 0;
  const completed: Array<{ taskId: string; message?: string | null }> = [];
  const failed: Array<{ taskId: string; error: unknown }> = [];
  const cancelled: Array<{ taskId: string; stateVersion?: number | null }> = [];
  const controller: ActivityController = {
    getTask: () => null,
    subscribe: () => () => {},
    startTask: (input) => {
      seq += 1;
      return {
        taskId: `task-${seq}`,
        operationId: input.operationId ?? `op-${seq}`,
        requestId: input.requestId ?? null,
        repoId: input.repoId ?? null,
        title: input.title,
        operationType: input.operationType,
        status: 'running',
        cancellable: Boolean(input.cancellable),
        cancelling: false,
        phase: input.phase ?? null,
        percent: null,
        startedAtMs: 0,
        finishedAtMs: null,
        durationMs: 0,
        errorSummary: null,
        errorCode: null,
        exitCode: null,
        subscriptionActive: false,
      };
    },
    completeTask: (taskId, info) => {
      completed.push({ taskId, message: info?.message });
      return true;
    },
    markConflict: () => true,
    failTask: (taskId, error) => {
      failed.push({ taskId, error });
      return true;
    },
    markCancelled: (taskId, info) => {
      cancelled.push({ taskId, stateVersion: info?.stateVersion });
      return true;
    },
    updateProgress: () => true,
    appendOutput: () => true,
    bindTaskCleanup: () => () => {},
    syncRepoSnapshot: () => {},
  };
  return { controller, completed, failed, cancelled };
}

/** 构造兼容 Svelte 5 自定义内存渲染器的最小 splitSlot Snippet */
function createClientSplitCaptureSnippet(
  renderer: InMemoryHost['renderer'],
  onCapture: (ctx: DiffViewerSplitSlotContext) => void,
) {
  return Object.assign(
    (anchor: unknown, getCtx: () => DiffViewerSplitSlotContext) => {
      void anchor;
      onCapture(getCtx());
    },
    { __renderer: renderer },
  );
}

/** 计算十六进制颜色的相对亮度与 WCAG 对比度（用于验证深浅主题危险按钮 AA 合规） */
function hexRelativeLuminance(hex: string): number {
  const clean = hex.replace('#', '');
  const r = Number.parseInt(clean.slice(0, 2), 16) / 255;
  const g = Number.parseInt(clean.slice(2, 4), 16) / 255;
  const b = Number.parseInt(clean.slice(4, 6), 16) / 255;
  const toLinear = (c: number) =>
    c <= 0.03928 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4;
  return 0.2126 * toLinear(r) + 0.7152 * toLinear(g) + 0.0722 * toLinear(b);
}

function hexContrastRatio(fgHex: string, bgHex: string): number {
  const l1 = hexRelativeLuminance(fgHex);
  const l2 = hexRelativeLuminance(bgHex);
  return (Math.max(l1, l2) + 0.05) / (Math.min(l1, l2) + 0.05);
}

afterEach(() => {
  setIpcTransportAdapter(null);
  repoStore.reset();
  draftStore.reset();
});

describe('12B.3 HunkActions 基准匹配、双 Hunk、真实 DOM 空占位零操作与同实例动态切换（c01 / P1-W2B-08 / P2-W2B-01）', () => {
  it('按 Unstaged / Staged / Commit 基准严格匹配动作，且 SSR 输出准确中文文案', () => {
    expect(resolveHunkActionsForBasis('Unstaged')).toEqual(['Stage', 'Discard']);
    expect(resolveHunkActionsForBasis('Staged')).toEqual(['Unstage']);
    expect(resolveHunkActionsForBasis('Commit')).toEqual([]);

    const unstagedHtml = render(HunkActions, {
      props: {
        basis: 'Unstaged',
        hunkId: 'hunk-0',
        hunkIndex: 0,
        hunkTitle: '@@ -1,3 +1,4 @@ (hunk-0)',
        onTriggerAction: () => {},
      },
    }).body;
    expect(unstagedHtml).toContain('data-testid="hunk-action-stage-0"');
    expect(unstagedHtml).toContain('data-testid="hunk-action-discard-0"');
    expect(unstagedHtml).not.toContain('hunk-action-unstage');

    const stagedHtml = render(HunkActions, {
      props: {
        basis: 'Staged',
        hunkId: 'hunk-1',
        hunkIndex: 1,
        hunkTitle: '@@ -10,2 +10,3 @@ (hunk-1)',
        onTriggerAction: () => {},
      },
    }).body;
    expect(stagedHtml).toContain('data-testid="hunk-action-unstage-1"');
    expect(stagedHtml).not.toContain('hunk-action-stage');
    expect(stagedHtml).not.toContain('hunk-action-discard');

    const commitHtml = render(HunkActions, {
      props: {
        basis: 'Commit',
        hunkId: 'hunk-0',
        hunkIndex: 0,
        hunkTitle: '@@ -1,2 +1,2 @@ (hunk-0)',
        onTriggerAction: () => {},
      },
    }).body;
    expect(commitHtml).not.toContain('hunk-action-');
    expect(commitHtml).not.toContain('data-hunk-actions');
  });

  it('UnifiedDiff 与 SplitDiff 支持双 Hunk（hunk-1/1），且 Split 空占位行真实 DOM 全子树零交互控件', async () => {
    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    try {
      const ClientUnifiedDiff = await compileClientSvelteComponent<
        Record<string, unknown>
      >('src/components/diff-viewer/UnifiedDiff.svelte', host.renderer);
      const ClientSplitDiff = await compileClientSvelteComponent<
        Record<string, unknown>
      >('src/components/diff-viewer/SplitDiff.svelte', host.renderer);

      const twoHunkDiff = makeTextDiff({
        basis: 'Unstaged',
        lines: makeTwoHunkLines(),
      });
      const unifiedTriggered: Array<{
        hunkId: string;
        hunkIndex: number;
        action: string;
      }> = [];
      const splitTriggered: Array<{
        hunkId: string;
        hunkIndex: number;
        action: string;
      }> = [];

      const unifiedRoot = host.createHostRoot();
      const mountedUnified = mount(ClientUnifiedDiff, {
        target: unifiedRoot,
        renderer: host.renderer,
        props: {
          diff: twoHunkDiff,
          hunkActionsEnabled: true,
          onRequestHunkAction: (target: HunkHeaderTarget, action: string) => {
            unifiedTriggered.push({
              hunkId: target.hunkId,
              hunkIndex: target.hunkIndex,
              action,
            });
          },
        },
      });
      flushSync();

      const unifiedStage1 = host.findByTestId(unifiedRoot, 'hunk-action-stage-1');
      expect(unifiedStage1).not.toBeNull();
      host.dispatchEvent(unifiedStage1!, 'click');
      expect(unifiedTriggered).toEqual([
        { hunkId: 'hunk-1', hunkIndex: 1, action: 'Stage' },
      ]);

      const splitRoot = host.createHostRoot();
      const mountedSplit = mount(ClientSplitDiff, {
        target: splitRoot,
        renderer: host.renderer,
        props: {
          diff: twoHunkDiff,
          hunkActionsEnabled: true,
          onRequestHunkAction: (target: HunkHeaderTarget, action: string) => {
            splitTriggered.push({
              hunkId: target.hunkId,
              hunkIndex: target.hunkIndex,
              action,
            });
          },
        },
      });
      flushSync();

      const splitStage1 = host.findByTestId(splitRoot, 'hunk-action-stage-1');
      expect(splitStage1).not.toBeNull();
      host.dispatchEvent(splitStage1!, 'click');
      expect(splitTriggered).toEqual([
        { hunkId: 'hunk-1', hunkIndex: 1, action: 'Stage' },
      ]);

      // 遍历真实 DOM 子树，确认所有空占位单元格及任意后代节点均无交互元素、tabindex 或事件处理属性
      const placeholders = collectByTestId(splitRoot, 'split-cell-placeholder');
      expect(placeholders.length).toBeGreaterThan(0);
      for (const placeholder of placeholders) {
        expect(placeholder.getAttribute('data-interactive')).toBe('false');
        expect(placeholder.getAttribute('aria-hidden')).toBe('true');
        const subtree = collectAllElements(placeholder);
        for (const el of subtree) {
          const tag = String(Reflect.get(el, 'tag') ?? '').toLowerCase();
          expect(['button', 'a', 'input', 'select', 'textarea']).not.toContain(
            tag,
          );
          expect(el.getAttribute('role')).not.toBe('button');
          expect(el.getAttribute('tabindex')).toBeNull();
          expect(el.getAttribute('data-hunk-action')).toBeNull();
          expect(el.getAttribute('data-hunk-actions')).toBeNull();
        }
      }

      unmount(mountedUnified);
      unmount(mountedSplit);
    } finally {
      restoreGlobals();
    }
  });

  it('同实例动态切换 ignoreWhitespace、basis 与 enableHunkActions：显式禁用与动态撤权严禁写入（P1-W2B-08）', async () => {
    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    try {
      const ClientDiffViewer = await compileClientSvelteComponent<
        Record<string, unknown>
      >('src/components/diff-viewer/DiffViewer.svelte', host.renderer);

      // 1. 显式传入 enableHunkActions={false} 且同时提供 onApplyHunk：绝对禁用，不渲染写按钮且零写入
      const blockedApply = vi.fn(async () => makeSnapshot({ stateVersion: 5 }));
      const disabledRoot = host.createHostRoot();
      const mountedDisabled = mount(ClientDiffViewer, {
        target: disabledRoot,
        renderer: host.renderer,
        props: {
          diff: makeTextDiff({ basis: 'Unstaged', ignoreWhitespace: false }),
          enableHunkActions: false,
          onApplyHunk: blockedApply,
        },
      });
      flushSync();
      expect(host.findByTestId(disabledRoot, 'hunk-actions-0')).toBeNull();
      expect(host.findByTestId(disabledRoot, 'hunk-action-stage-0')).toBeNull();
      expect(blockedApply).not.toHaveBeenCalled();
      unmount(mountedDisabled);

      // 2. 同实例响应式动态切换 ignoreWhitespace / basis / enableHunkActions
      const iwSig = fromStore(writable(true));
      const basisSig = fromStore(writable<DiffBasis>('Unstaged'));
      const enabledSig = fromStore(writable<boolean | undefined>(true));
      const diffSig = fromStore(
        writable(
          makeTextDiff({
            basis: 'Unstaged',
            ignoreWhitespace: true,
            lines: makeTwoHunkLines(),
          }),
        ),
      );
      const sentRequests: ApplyHunkRequest[] = [];
      const applySpy = vi.fn(async (req: ApplyHunkRequest) => {
        sentRequests.push(req);
        return makeSnapshot({ stateVersion: 4 + sentRequests.length });
      });

      const root = host.createHostRoot();
      const mounted = mount(ClientDiffViewer, {
        target: root,
        renderer: host.renderer,
        props: {
          get diff() {
            return diffSig.current;
          },
          get basis() {
            return basisSig.current;
          },
          get ignoreWhitespace() {
            return iwSig.current;
          },
          get enableHunkActions() {
            return enabledSig.current;
          },
          onBasisChange: (next: DiffBasis) => {
            basisSig.current = next;
          },
          onIgnoreWhitespaceChange: (next: boolean) => {
            iwSig.current = next;
          },
          onApplyHunk: applySpy,
        },
      });
      flushSync();

      // 2a. 初始 ignoreWhitespace=true：按钮禁用，点击零写入
      const stageBtn0 = host.findByTestId(root, 'hunk-action-stage-0');
      expect(stageBtn0?.getAttribute('aria-disabled')).toBe('true');
      expect(
        host.findByTestId(root, 'hunk-ignore-whitespace-hint-0'),
      ).not.toBeNull();
      host.dispatchEvent(stageBtn0!, 'click');
      await flushMicrotasks();
      expect(sentRequests).toHaveLength(0);

      // 2b. 同实例关闭 ignoreWhitespace：恢复可用并可对第二个 Hunk（hunk-1）发起写入
      iwSig.current = false;
      diffSig.current = makeTextDiff({
        basis: 'Unstaged',
        ignoreWhitespace: false,
        lines: makeTwoHunkLines(),
      });
      flushSync();

      const stageBtn1 = host.findByTestId(root, 'hunk-action-stage-1');
      expect(stageBtn1?.getAttribute('aria-disabled')).toBeNull();
      host.dispatchEvent(stageBtn1!, 'click');
      await flushMicrotasks();
      flushSync();

      expect(sentRequests).toHaveLength(1);
      expect(validateApplyHunkRequest(sentRequests[0]).ok).toBe(true);
      expect(sentRequests[0]).toMatchObject({
        hunkId: 'hunk-1',
        hunkIndex: 1,
        action: 'Stage',
        ignoreWhitespace: false,
      });

      // 2c. 打开 Discard 确认框后同实例动态撤销 enableHunkActions=false：确认框立即关闭且零写入
      host.dispatchEvent(
        host.findByTestId(root, 'hunk-action-discard-0')!,
        'click',
      );
      flushSync();
      expect(host.findByTestId(root, 'hunk-discard-dialog')).not.toBeNull();

      enabledSig.current = false;
      flushSync();
      expect(host.findByTestId(root, 'hunk-discard-dialog')).toBeNull();
      expect(host.findByTestId(root, 'hunk-actions-0')).toBeNull();
      expect(sentRequests).toHaveLength(1);

      // 2d. 重新启用能力并同实例切换基准 Staged -> Commit
      enabledSig.current = true;
      basisSig.current = 'Staged';
      diffSig.current = makeTextDiff({
        basis: 'Staged',
        ignoreWhitespace: false,
      });
      flushSync();
      expect(host.findByTestId(root, 'hunk-action-unstage-0')).not.toBeNull();
      expect(host.findByTestId(root, 'hunk-action-stage-0')).toBeNull();

      basisSig.current = 'Commit';
      diffSig.current = makeTextDiff({
        basis: 'Commit',
        commitOid: 'b'.repeat(40),
        ignoreWhitespace: false,
      });
      flushSync();
      expect(host.findByTestId(root, 'hunk-actions-0')).toBeNull();

      unmount(mounted);
    } finally {
      restoreGlobals();
    }
  });

  it('未跟踪文本文件保留 Stage Hunk 并隐藏必拒 Discard Hunk（附废纸篓引导），超大未跟踪摘要无无效局部写按钮（P2-W2B-01）', async () => {
    const untrackedStatus = makeFileEntry({
      repoPath: 'notes/new.txt',
      indexStatus: 'Untracked',
      worktreeStatus: 'Untracked',
    });
    const normalUntrackedDiff = makeTextDiff({
      repoPath: 'notes/new.txt',
      basis: 'Unstaged',
      oldMode: null,
      oldPath: null,
      newMode: '100644',
      newPath: 'notes/new.txt',
      summaryOnly: false,
    });
    const oversizedUntrackedDiff = makeTextDiff({
      repoPath: 'notes/huge.txt',
      basis: 'Unstaged',
      oldMode: null,
      oldPath: null,
      newMode: '100644',
      newPath: 'notes/huge.txt',
      summaryOnly: true,
      truncatedReasons: ['MaxBytes'],
    });

    const normalCap = evaluateHunkCapabilitiesForDiff({
      diff: normalUntrackedDiff,
      fileStatus: untrackedStatus,
      basis: 'Unstaged',
    });
    expect(normalCap.isUntrackedFile).toBe(true);
    expect(normalCap.allowedActions).toEqual(['Stage']);
    expect(normalCap.untrackedDiscardHint).toContain('废纸篓');

    const oversizedCap = evaluateHunkCapabilitiesForDiff({
      diff: oversizedUntrackedDiff,
      fileStatus: makeFileEntry({
        repoPath: 'notes/huge.txt',
        indexStatus: 'Untracked',
        worktreeStatus: 'Untracked',
      }),
      basis: 'Unstaged',
    });
    expect(oversizedCap.isOversizedUntracked).toBe(true);
    expect(oversizedCap.allowedActions).toEqual([]);

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    try {
      const ClientDiffViewer = await compileClientSvelteComponent<
        Record<string, unknown>
      >('src/components/diff-viewer/DiffViewer.svelte', host.renderer);
      const sentReqs: ApplyHunkRequest[] = [];
      const diffSig = fromStore(writable(normalUntrackedDiff));
      const statusSig = fromStore(writable(untrackedStatus));

      const root = host.createHostRoot();
      const mounted = mount(ClientDiffViewer, {
        target: root,
        renderer: host.renderer,
        props: {
          get diff() {
            return diffSig.current;
          },
          get fileStatus() {
            return statusSig.current;
          },
          onApplyHunk: async (req: ApplyHunkRequest) => {
            sentReqs.push(req);
            return makeSnapshot({ stateVersion: 5 });
          },
        },
      });
      flushSync();

      // 普通未跟踪文本：Stage Hunk 可用，Discard Hunk 隐藏并提供废纸篓引导
      expect(host.findByTestId(root, 'hunk-action-stage-0')).not.toBeNull();
      expect(host.findByTestId(root, 'hunk-action-discard-0')).toBeNull();
      expect(
        host.findByTestId(root, 'hunk-untracked-discard-hint-0'),
      ).not.toBeNull();

      host.dispatchEvent(
        host.findByTestId(root, 'hunk-action-stage-0')!,
        'click',
      );
      await flushMicrotasks();
      expect(sentReqs).toHaveLength(1);
      expect(sentReqs[0].action).toBe('Stage');
      expect(validateApplyHunkRequest(sentReqs[0]).ok).toBe(true);

      // 同实例切换到超大未跟踪文本摘要：无任何局部写入按钮且展示引导提示
      statusSig.current = makeFileEntry({
        repoPath: 'notes/huge.txt',
        indexStatus: 'Untracked',
        worktreeStatus: 'Untracked',
      });
      diffSig.current = oversizedUntrackedDiff;
      flushSync();

      expect(host.findByTestId(root, 'hunk-actions-0')).toBeNull();
      expect(host.findByTestId(root, 'hunk-action-stage-0')).toBeNull();
      expect(host.findByTestId(root, 'hunk-action-discard-0')).toBeNull();
      const notice = host.findByTestId(root, 'diff-hunk-unsupported-notice');
      expect(notice).not.toBeNull();
      expect(readNodeText(notice!)).toContain('超大未跟踪文本文件');

      unmount(mounted);
    } finally {
      restoreGlobals();
    }
  });
});

describe('12B.3 旧 Hunk 回调拦截、跨仓 A→B→A 隔离、模态焦点拦截与写后重扫恢复（P1-W2B-03/04/06/07 / P2-W2B-02）', () => {
  it('自定义 splitSlot 缓存 A 仓旧 Hunk 回调并在切到 B 仓后调用：严格拒绝且零写入（P1-W2B-03）', async () => {
    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    try {
      const ClientDiffViewer = await compileClientSvelteComponent<
        Record<string, unknown>
      >('src/components/diff-viewer/DiffViewer.svelte', host.renderer);

      const capturedCallbacks: Array<
        (target: HunkHeaderTarget, action: HunkAction) => void
      > = [];
      const sentReqs: ApplyHunkRequest[] = [];
      const diffSig = fromStore(
        writable(
          makeTextDiff({
            repoId: 'repo-A',
            repoPath: 'A.txt',
            sourceFingerprint: 'sha256:fp-A',
            stateVersion: 3,
            indexVersion: 2,
          }),
        ),
      );
      const genSig = fromStore(writable(1));

      const root = host.createHostRoot();
      const mounted = mount(ClientDiffViewer, {
        target: root,
        renderer: host.renderer,
        props: {
          get diff() {
            return diffSig.current;
          },
          get selectionGeneration() {
            return genSig.current;
          },
          viewMode: 'split',
          splitSlot: createClientSplitCaptureSnippet(host.renderer, (ctx) => {
            if (ctx.onRequestHunkAction) {
              capturedCallbacks.push(ctx.onRequestHunkAction);
            }
          }),
          onApplyHunk: async (req: ApplyHunkRequest) => {
            sentReqs.push(req);
            return makeSnapshot({ repoId: req.repoId, stateVersion: 10 });
          },
        },
      });
      flushSync();
      expect(capturedCallbacks).toHaveLength(1);
      const staleCallbackForA = capturedCallbacks[0];

      // 切换至 B 仓 B.txt
      genSig.current = 2;
      diffSig.current = makeTextDiff({
        repoId: 'repo-B',
        repoPath: 'B.txt',
        sourceFingerprint: 'sha256:fp-B',
        stateVersion: 5,
        indexVersion: 3,
      });
      flushSync();

      // 恶意或竞态触发 A 仓旧回调：严禁拼装 B 仓指纹发起写请求
      staleCallbackForA(
        {
          hunkId: 'hunk-0',
          hunkIndex: 0,
          title: '@@ -1,3 +1,4 @@ (hunk-0)',
          lineCount: 5,
          byteSize: 64,
        },
        'Stage',
      );
      await flushMicrotasks();
      expect(sentReqs).toHaveLength(0);
      expect(host.findByTestId(root, 'diff-hunk-feedback')).toBeNull();

      unmount(mounted);
    } finally {
      restoreGlobals();
    }
  });

  it('A 仓 Hunk 写入在途时切至 B 仓（及 A→B→A 切回）：B 仓不禁用不显示暂存中，A 迟到返回不污染反馈与刷新（P1-W2B-04）', async () => {
    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    try {
      const ClientDiffViewer = await compileClientSvelteComponent<
        Record<string, unknown>
      >('src/components/diff-viewer/DiffViewer.svelte', host.renderer);

      const gateA = createDeferred<RepoSnapshot>();
      const sentReqs: ApplyHunkRequest[] = [];
      const refreshCalls: Array<{ reason: string; repoId?: string }> = [];
      const feedbackEvents: Array<{ repoId?: string | null; title: string }> =
        [];

      const diffSig = fromStore(
        writable(
          makeTextDiff({
            repoId: 'repo-A',
            repoPath: 'src/a.ts',
            sourceFingerprint: 'sha256:fp-A',
          }),
        ),
      );
      const genSig = fromStore(writable(1));

      const root = host.createHostRoot();
      const mounted = mount(ClientDiffViewer, {
        target: root,
        renderer: host.renderer,
        props: {
          get diff() {
            return diffSig.current;
          },
          get selectionGeneration() {
            return genSig.current;
          },
          onApplyHunk: async (req: ApplyHunkRequest) => {
            sentReqs.push(req);
            if (req.repoId === 'repo-A') {
              return await gateA.promise;
            }
            return makeSnapshot({ repoId: req.repoId, stateVersion: 9 });
          },
          onRefreshAfterHunk: async (
            reason: string,
            ctx?: { repoId: string; selectionGeneration?: number },
          ) => {
            refreshCalls.push({ reason, repoId: ctx?.repoId });
            return true;
          },
          onHunkFeedback: (fb: { repoId?: string | null; title: string }) => {
            feedbackEvents.push({ repoId: fb.repoId, title: fb.title });
          },
        },
      });
      flushSync();

      // 1. A 仓发起 Stage Hunk（在途挂起）
      const stageBtnA = host.findByTestId(root, 'hunk-action-stage-0')!;
      host.dispatchEvent(stageBtnA, 'click');
      flushSync();
      expect(readNodeText(stageBtnA)).toContain('暂存中');

      // 2. 切至 B 仓：B 仓同序号 Hunk 按钮立即可用、不显示“暂存中”
      genSig.current = 2;
      diffSig.current = makeTextDiff({
        repoId: 'repo-B',
        repoPath: 'src/b.ts',
        sourceFingerprint: 'sha256:fp-B',
      });
      flushSync();

      const stageBtnB = host.findByTestId(root, 'hunk-action-stage-0')!;
      expect(stageBtnB.getAttribute('aria-disabled')).toBeNull();
      expect(readNodeText(stageBtnB)).toContain('暂存区块');
      expect(readNodeText(stageBtnB)).not.toContain('暂存中');

      // 3. 让 A 仓延迟返回 StaleState：B 仓反馈条无污染、刷新回调未对 B 仓调用
      gateA.reject({
        code: 'StaleState',
        message: 'A 仓工作区已变更',
        retryable: false,
        details: null,
      } satisfies CommandError);
      await flushMicrotasks();
      flushSync();

      expect(host.findByTestId(root, 'diff-hunk-feedback')).toBeNull();
      expect(feedbackEvents).toHaveLength(0);
      expect(refreshCalls).toHaveLength(0);

      // 4. 再测 A → B → A 切回（新代次 3）：旧 A2 迟到不污染新 A
      const gateA2 = createDeferred<RepoSnapshot>();
      genSig.current = 3;
      diffSig.current = makeTextDiff({
        repoId: 'repo-A',
        repoPath: 'src/a.ts',
        sourceFingerprint: 'sha256:fp-A-v2',
        stateVersion: 6,
        indexVersion: 3,
      });
      flushSync();

      // 启动新 A 的一次写入再切换 B -> A（新代次 5）
      const root2 = host.createHostRoot();
      const diffSig2 = fromStore(
        writable(
          makeTextDiff({
            repoId: 'repo-A',
            repoPath: 'src/a.ts',
            sourceFingerprint: 'sha256:fp-A2',
          }),
        ),
      );
      const genSig2 = fromStore(writable(10));
      const refreshCalls2: Array<{ reason: string; repoId?: string }> = [];
      const mounted2 = mount(ClientDiffViewer, {
        target: root2,
        renderer: host.renderer,
        props: {
          get diff() {
            return diffSig2.current;
          },
          get selectionGeneration() {
            return genSig2.current;
          },
          onApplyHunk: async () => await gateA2.promise,
          onRefreshAfterHunk: async (
            reason: string,
            ctx?: { repoId: string },
          ) => {
            refreshCalls2.push({ reason, repoId: ctx?.repoId });
            return true;
          },
        },
      });
      flushSync();

      host.dispatchEvent(
        host.findByTestId(root2, 'hunk-action-stage-0')!,
        'click',
      );
      flushSync();
      // A -> B -> A
      genSig2.current = 11;
      diffSig2.current = makeTextDiff({
        repoId: 'repo-B',
        repoPath: 'src/b.ts',
        sourceFingerprint: 'sha256:fp-B2',
      });
      flushSync();
      genSig2.current = 12;
      diffSig2.current = makeTextDiff({
        repoId: 'repo-A',
        repoPath: 'src/a.ts',
        sourceFingerprint: 'sha256:fp-A2',
      });
      flushSync();

      gateA2.reject({
        code: 'StaleState',
        message: '旧代次 A 仓迟到过期错误',
        retryable: false,
        details: null,
      } satisfies CommandError);
      await flushMicrotasks();
      flushSync();

      expect(host.findByTestId(root2, 'diff-hunk-feedback')).toBeNull();
      expect(refreshCalls2).toHaveLength(0);

      unmount(mounted2);
      unmount(mounted);
    } finally {
      restoreGlobals();
    }
  });

  it('外部操作清空最后一个可操作文件（InvalidInput + 版本推进）立即作废旧选区并刷新最新指纹（P1-W2B-06）', async () => {
    const nature = classifyHunkErrorNature(
      {
        code: 'InvalidInput',
        message: 'No unstaged or conflicted files are available to stage',
        retryable: false,
        details: null,
        latestStateVersion: 4,
        latestIndexVersion: 2,
      },
      { expectedStateVersion: 3, expectedIndexVersion: 2 },
    );
    expect(nature.hasVersionAdvancement).toBe(true);
    expect(nature.isCapabilityChanged).toBe(true);
    expect(nature.isStale).toBe(true);
    expect(nature.shouldInvalidateAndRefresh).toBe(true);

    // 即使消息未知但 latestIndexVersion 推进，也必须识别为过期并刷新
    const versionOnlyNature = classifyHunkErrorNature(
      {
        code: 'InvalidInput',
        message: 'custom backend rejection',
        retryable: false,
        details: null,
        latestStateVersion: 3,
        latestIndexVersion: 5,
      },
      { expectedStateVersion: 3, expectedIndexVersion: 2 },
    );
    expect(versionOnlyNature.isStale).toBe(true);
    expect(versionOnlyNature.shouldInvalidateAndRefresh).toBe(true);

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    try {
      const ClientDiffViewer = await compileClientSvelteComponent<
        Record<string, unknown>
      >('src/components/diff-viewer/DiffViewer.svelte', host.renderer);

      let fetchSeq = 0;
      const controller = createDiffViewerController({
        fetcher: async (req) => {
          fetchSeq += 1;
          return makeTextDiff({
            repoId: req.repoId,
            repoPath: req.repoPath,
            basis: req.basis,
            stateVersion: req.stateVersion,
            indexVersion: req.indexVersion,
            requestId: req.requestId ?? `req-${fetchSeq}`,
            sourceFingerprint: `sha256:fp-refreshed-${fetchSeq}`,
          });
        },
      });
      await controller.setTarget({
        repoId: 'repo-12b3',
        repoPath: 'src/last.ts',
        displayPath: 'src/last.ts',
        stateVersion: 3,
        indexVersion: 2,
      });

      const refreshLog: string[] = [];
      const sentReqs: ApplyHunkRequest[] = [];
      let shouldFailCapability = true;

      const root = host.createHostRoot();
      const mounted = mount(ClientDiffViewer, {
        target: root,
        renderer: host.renderer,
        props: {
          controller,
          onApplyHunk: async (req: ApplyHunkRequest) => {
            sentReqs.push(req);
            if (shouldFailCapability) {
              shouldFailCapability = false;
              throw {
                code: 'InvalidInput',
                message:
                  'No unstaged or conflicted files are available to stage',
                retryable: false,
                details: null,
                latestStateVersion: 4,
                latestIndexVersion: 2,
              } satisfies CommandError;
            }
            return makeSnapshot({ stateVersion: 5, indexVersion: 3 });
          },
          onRefreshAfterHunk: async (reason: string) => {
            refreshLog.push(reason);
            await controller.setTarget({
              repoId: 'repo-12b3',
              repoPath: 'src/last.ts',
              displayPath: 'src/last.ts',
              stateVersion: 4,
              indexVersion: 2,
            });
            return true;
          },
        },
      });
      flushSync();

      host.dispatchEvent(
        host.findByTestId(root, 'hunk-action-stage-0')!,
        'click',
      );
      await flushMicrotasks();
      flushSync();

      expect(refreshLog).toEqual(['stale']);
      expect(controller.getState().activeDiff?.sourceFingerprint).toBe(
        'sha256:fp-refreshed-2',
      );
      const fb = host.findByTestId(root, 'diff-hunk-feedback');
      expect(fb?.getAttribute('data-stale-invalidated')).toBe('true');

      // 再次点击 Stage，验证发出的请求携带刷新后的最新指纹与最新版本号
      host.dispatchEvent(
        host.findByTestId(root, 'hunk-action-stage-0')!,
        'click',
      );
      await flushMicrotasks();
      flushSync();

      expect(sentReqs).toHaveLength(2);
      expect(sentReqs[1].sourceFingerprint).toBe('sha256:fp-refreshed-2');
      expect(sentReqs[1].expectedStateVersion).toBe(4);
      expect(validateApplyHunkRequest(sentReqs[1]).ok).toBe(true);

      unmount(mounted);
      controller.dispose();
    } finally {
      restoreGlobals();
    }
  });

  it('写后重扫失败区分三种终态，绝不吞掉补偿刷新失败并在恢复完成前阻止重复提交（P1-W2B-07）', async () => {
    // 1. 纯分类验证：StaleState + needsRecovery=true 绝不显示“已拒绝写入”
    const uncertainStale = classifyHunkApplyError(
      {
        code: 'StaleState',
        message: 'write failed and post-write rescan failed',
        retryable: false,
        details: {
          needsRecovery: true,
          writeSucceeded: false,
          rescanError: 'git status timeout',
        },
      },
      'Stage',
      'src/demo.ts',
    );
    expect(uncertainStale.needsRecovery).toBe(true);
    expect(uncertainStale.outcomeKind).toBe('uncertain_needs_recovery');
    expect(uncertainStale.title).not.toContain('已拒绝写入');
    expect(uncertainStale.message).not.toContain('已刷新最新差异');

    const writeOkRescanFail = classifyHunkApplyError(
      {
        code: 'IoError',
        message: 'post-write rescan failed',
        retryable: true,
        details: {
          needsRecovery: true,
          writeSucceeded: true,
          rescanError: 'disk busy',
        },
      },
      'Stage',
      'src/demo.ts',
    );
    expect(writeOkRescanFail.needsRecovery).toBe(true);
    expect(writeOkRescanFail.outcomeKind).toBe('write_succeeded_refresh_failed');

    // 2. 组件挂载验证：补偿刷新失败绝不被吞掉、不宣称已刷新且阻断恢复前重复点击
    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    try {
      const ClientDiffViewer = await compileClientSvelteComponent<
        Record<string, unknown>
      >('src/components/diff-viewer/DiffViewer.svelte', host.renderer);
      const sentReqs: ApplyHunkRequest[] = [];
      const refreshReasons: string[] = [];
      const diffSig = fromStore(
        writable(makeTextDiff({ stateVersion: 3, indexVersion: 2 })),
      );

      const root = host.createHostRoot();
      const mounted = mount(ClientDiffViewer, {
        target: root,
        renderer: host.renderer,
        props: {
          get diff() {
            return diffSig.current;
          },
          onApplyHunk: async (req: ApplyHunkRequest) => {
            sentReqs.push(req);
            throw {
              code: 'IoError',
              message: 'Write succeeded, but post-write rescan failed',
              retryable: true,
              details: {
                needsRecovery: true,
                writeSucceeded: true,
                rescanError: 'index read failed',
              },
            } satisfies CommandError;
          },
          onRefreshAfterHunk: async (reason: string) => {
            refreshReasons.push(reason);
            return {
              ok: false,
              error: { message: '补偿重扫仍超时' },
            };
          },
        },
      });
      flushSync();

      host.dispatchEvent(
        host.findByTestId(root, 'hunk-action-stage-0')!,
        'click',
      );
      await flushMicrotasks();
      flushSync();

      expect(refreshReasons).toEqual(['recovery']);
      const fb = host.findByTestId(root, 'diff-hunk-feedback');
      expect(fb?.getAttribute('data-feedback-level')).toBe('error');
      expect(fb?.getAttribute('data-needs-recovery')).toBe('true');
      const fbText = readNodeText(fb!);
      expect(fbText).toContain('自动补偿刷新失败');
      expect(fbText).toContain('补偿重扫仍超时');
      expect(fbText).not.toContain('已刷新最新差异');

      // 恢复完成前按钮禁用且再次点击零写入
      const stageBtn = host.findByTestId(root, 'hunk-action-stage-0')!;
      expect(stageBtn.getAttribute('aria-disabled')).toBe('true');
      host.dispatchEvent(stageBtn, 'click');
      await flushMicrotasks();
      expect(sentReqs).toHaveLength(1);

      // 外部手动刷新推进版本后自动解除恢复阻断
      diffSig.current = makeTextDiff({
        stateVersion: 4,
        indexVersion: 2,
        sourceFingerprint: 'sha256:fp-recovered',
      });
      flushSync();
      expect(
        host.findByTestId(root, 'hunk-action-stage-0')?.getAttribute(
          'aria-disabled',
        ),
      ).toBeNull();

      unmount(mounted);
    } finally {
      restoreGlobals();
    }

    // 3. 主壳控制器验证：Discard refreshFailed=true 时 Activity 记失败（不记成功）且按仓标记 needsRecovery，补偿刷新返回可核实结果
    const activityRec = makeRecordingActivityController();
    const repoOpState = createRepoOperationState();
    const genA = repoStore.selectRepo('repo-A');
    repoStore.applySnapshot(
      makeSnapshot({ repoId: 'repo-A', stateVersion: 5, indexVersion: 2 }),
      { generation: genA },
    );

    let rescanShouldFail = true;
    const rescanTargetCalls: string[] = [];
    const m12Ops = createWorkingCopyM12Operations({
      activityController: activityRec.controller,
      repoOperationState: repoOpState,
      invokeCancelBackendOperation: async () => {},
      isSameActiveRepoSession: (id, gen) =>
        repoStore.activeRepoId === id && repoStore.selectionGeneration === gen,
      rescanRepoSnapshot: async (id) => {
        rescanTargetCalls.push(id);
        if (rescanShouldFail) {
          throw {
            code: 'IoError',
            message: '补偿刷新磁盘不可读',
            retryable: true,
            details: null,
          } satisfies CommandError;
        }
        return makeSnapshot({ repoId: id, stateVersion: 6, indexVersion: 2 });
      },
      syncStoresAfterSnapshotApplied: () => {},
    });

    setIpcTransportAdapter({
      async invoke<T>(command: string): Promise<T> {
        if (command === IPC_COMMANDS.REPO_DISCARD_FILES) {
          return {
            snapshot: makeSnapshot({
              repoId: 'repo-A',
              stateVersion: 5,
              indexVersion: 2,
            }),
            results: [{ repoPath: 'src/a.ts', kind: 'RestoredTracked' }],
            refreshFailed: true,
            refreshError: '写后重扫失败',
          } satisfies DiscardFilesResponse as T;
        }
        throw {
          code: 'NotImplemented',
          message: command,
          retryable: false,
          details: null,
        };
      },
    });

    await m12Ops.discardFiles({
      repoId: 'repo-A',
      paths: ['src/a.ts'],
      expectedTargets: [
        {
          repoPath: 'src/a.ts',
          kind: 'RegularFile',
          contentSha256: TEST_SHA256,
          byteLen: 12,
          identityToken: '1:0:1',
          preparationToken: TEST_PREP_TOKEN,
        },
      ],
      operationId: 'op-discard-refresh-fail',
      expectedStateVersion: 5,
      expectedIndexVersion: 2,
    });

    expect(activityRec.completed).toHaveLength(0);
    expect(activityRec.failed).toHaveLength(1);
    expect(repoOpState.isRepoNeedsRecovery('repo-A')).toBe(true);

    // 补偿刷新失败返回 { ok: false, error } 且保持恢复阻断
    const failedRefresh = await m12Ops.refreshRepoForM12({
      repoId: 'repo-A',
      selectionGeneration: genA,
    });
    expect(failedRefresh.ok).toBe(false);
    expect(failedRefresh.error?.message).toContain('补偿刷新磁盘不可读');
    expect(repoOpState.isRepoNeedsRecovery('repo-A')).toBe(true);

    // 切至 B 仓后再用旧 A 上下文调 refreshRepoForM12：绝不对 B 仓发刷新请求
    const genB = repoStore.selectRepo('repo-B');
    repoStore.applySnapshot(
      makeSnapshot({ repoId: 'repo-B', stateVersion: 2, indexVersion: 1 }),
      { generation: genB },
    );
    const staleRefresh = await m12Ops.refreshRepoForM12({
      repoId: 'repo-A',
      selectionGeneration: genA,
    });
    expect(staleRefresh.ok).toBe(false);
    expect(staleRefresh.staleSession).toBe(true);
    expect(rescanTargetCalls).toEqual(['repo-A']);

    // 切回 A 仓并让补偿刷新成功：清除 needsRecovery
    const genA2 = repoStore.selectRepo('repo-A');
    repoStore.applySnapshot(
      makeSnapshot({ repoId: 'repo-A', stateVersion: 5, indexVersion: 2 }),
      { generation: genA2 },
    );
    rescanShouldFail = false;
    const okRefresh = await m12Ops.refreshRepoForM12({
      repoId: 'repo-A',
      selectionGeneration: genA2,
    });
    expect(okRefresh.ok).toBe(true);
    expect(repoOpState.isRepoNeedsRecovery('repo-A')).toBe(false);
  });

  it('HunkDiscardDialog 模态焦点循环、恢复焦点，且打开期间拦截背景 Stage 写操作（P2-W2B-02）', async () => {
    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    try {
      const ClientDiffViewer = await compileClientSvelteComponent<
        Record<string, unknown>
      >('src/components/diff-viewer/DiffViewer.svelte', host.renderer);
      const sentReqs: ApplyHunkRequest[] = [];
      let activeEl: unknown = null;
      const focusLog: string[] = [];

      const root = host.createHostRoot();
      const mounted = mount(ClientDiffViewer, {
        target: root,
        renderer: host.renderer,
        props: {
          diff: makeTextDiff({ basis: 'Unstaged', lines: makeTwoHunkLines() }),
          onApplyHunk: async (req: ApplyHunkRequest) => {
            sentReqs.push(req);
            return makeSnapshot({ stateVersion: 6 });
          },
        },
      });
      flushSync();

      const discardBtn0 = host.findByTestId(root, 'hunk-action-discard-0')!;
      Reflect.set(discardBtn0, 'focus', () => {
        activeEl = discardBtn0;
        focusLog.push('trigger-discard-0');
      });
      activeEl = discardBtn0;
      const docObj = (globalThis as { document?: object }).document;
      if (docObj) {
        Object.defineProperty(docObj, 'activeElement', {
          configurable: true,
          get: () => activeEl,
        });
      }

      // 打开 Discard 确认框
      host.dispatchEvent(discardBtn0, 'click');
      flushSync();
      const dialog = host.findByTestId(root, 'hunk-discard-dialog')!;
      expect(dialog).not.toBeNull();

      const closeBtn = host.findByTestId(root, 'hunk-discard-close-btn')!;
      const cancelBtn = host.findByTestId(root, 'hunk-discard-cancel-btn')!;
      const confirmBtn = host.findByTestId(root, 'hunk-discard-confirm-btn')!;
      for (const [name, el] of [
        ['close', closeBtn],
        ['cancel', cancelBtn],
        ['confirm', confirmBtn],
      ] as const) {
        Reflect.set(el, 'focus', () => {
          activeEl = el;
          focusLog.push(name);
        });
      }

      // Tab 从最后一个按钮（confirm）循环回到第一个按钮（close）
      activeEl = confirmBtn;
      host.dispatchEvent(dialog, 'keydown', {
        key: 'Tab',
        shiftKey: false,
        preventDefault() {},
        stopPropagation() {},
      });
      expect(activeEl).toBe(closeBtn);

      // Shift+Tab 从第一个按钮（close）循环回到最后一个按钮（confirm）
      host.dispatchEvent(dialog, 'keydown', {
        key: 'Tab',
        shiftKey: true,
        preventDefault() {},
        stopPropagation() {},
      });
      expect(activeEl).toBe(confirmBtn);

      // 确认框打开期间点击背景 Stage 按钮必须被拦截，零写入且确认框保持打开
      const bgStageBtn = host.findByTestId(root, 'hunk-action-stage-1')!;
      expect(bgStageBtn.getAttribute('aria-disabled')).toBe('true');
      host.dispatchEvent(bgStageBtn, 'click');
      await flushMicrotasks();
      expect(sentReqs).toHaveLength(0);
      expect(host.findByTestId(root, 'hunk-discard-dialog')).not.toBeNull();

      // 关闭确认框后恢复触发元素焦点
      host.dispatchEvent(cancelBtn, 'click');
      flushSync();
      expect(host.findByTestId(root, 'hunk-discard-dialog')).toBeNull();
      expect(focusLog[focusLog.length - 1]).toBe('trigger-discard-0');

      unmount(mounted);
    } finally {
      restoreGlobals();
    }
  });
});

describe('12B.3 真实未跟踪状态（P1-W2B-01）、Discard 版本漂移（P1-W2B-02）与 FileList 跨仓代次隔离（P1-W2B-05 / P2-W2B-02/06）', () => {
  it('真实 Untracked/Untracked 与 Deleted/Untracked 夹具正确驱动 Ignore 能力与 Discard 废纸篓确认框（P1-W2B-01）', async () => {
    const pureUntracked = makeFileEntry({
      repoPath: 'logs/raw.log',
      indexStatus: 'Untracked',
      worktreeStatus: 'Untracked',
    });
    const rmCachedEntry = makeFileEntry({
      repoPath: 'cache/kept.tmp',
      indexStatus: 'Deleted',
      worktreeStatus: 'Untracked',
    });
    const trackedModified = makeFileEntry({
      repoPath: 'src/tracked.ts',
      indexStatus: 'Unmodified',
      worktreeStatus: 'Modified',
    });

    expect(isWorktreeUntrackedEntry(pureUntracked)).toBe(true);
    expect(isTrackedFileEntry(pureUntracked)).toBe(false);
    expect(isWorktreeUntrackedEntry(rmCachedEntry)).toBe(true);
    expect(isIndexDeletedWithUntrackedWorktree(rmCachedEntry)).toBe(true);
    expect(isTrackedFileEntry(rmCachedEntry)).toBe(false);
    expect(isTrackedFileEntry(trackedModified)).toBe(true);

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    try {
      const ClientFileList = await compileClientSvelteComponent<
        Record<string, unknown>
      >('src/components/working-copy/FileList.svelte', host.renderer);

      const discardReqs: DiscardFilesRequest[] = [];
      const ignoreReqs: AppendGitignoreRequest[] = [];
      const root = host.createHostRoot();
      const mounted = mount(ClientFileList, {
        target: root,
        renderer: host.renderer,
        props: {
          repoId: 'repo-12b3',
          worktreePath: '/workspace/turret-demo',
          stateVersion: 7,
          indexVersion: 4,
          files: [pureUntracked, rmCachedEntry, trackedModified],
          onPrepareDiscardFiles: async (
            req: PrepareDiscardFilesRequest,
          ): Promise<PrepareDiscardFilesResponse> => ({
            repoId: req.repoId,
            stateVersion: 7,
            indexVersion: 4,
            expectedTargets: req.paths.map((p) => ({
              repoPath: p,
              kind: 'RegularFile',
              contentSha256: TEST_SHA256,
              byteLen: 24,
              identityToken: '1:0:101',
              preparationToken: TEST_PREP_TOKEN,
            })),
          }),
          onDiscardFiles: async (
            req: DiscardFilesRequest,
          ): Promise<DiscardFilesResponse> => {
            discardReqs.push(req);
            return {
              snapshot: makeSnapshot({
                stateVersion: 8,
                indexVersion: 4,
                files: [],
              }),
              results: req.paths.map((p) => ({
                repoPath: p,
                kind: 'TrashedUntracked',
                trashedPath: `/Trash/${path.basename(p)}`,
              })),
            };
          },
          onAppendGitignore: async (
            req: AppendGitignoreRequest,
          ): Promise<AppendGitignoreResponse> => {
            ignoreReqs.push(req);
            return {
              snapshot: makeSnapshot({ stateVersion: 8, indexVersion: 4 }),
              rule: req.expectedRule,
              alreadyPresent: false,
            };
          },
        },
      });
      flushSync();

      const rows = collectByTestId(root, 'file-list-file-row');

      // 1. 普通 Untracked/Untracked：三种 Ignore 全部启用，无已追踪提示；Discard 归入废纸篓分组
      const pureRow = rows.find(
        (r) => r.getAttribute('data-repo-path') === 'logs/raw.log',
      )!;
      host.dispatchEvent(pureRow, 'contextmenu', {
        clientX: 100,
        clientY: 100,
        preventDefault() {},
      });
      flushSync();
      expect(
        host.findByTestId(root, 'file-menu-ignore-tracked-notice'),
      ).toBeNull();
      expect(
        host
          .findByTestId(root, 'file-menu-action-ignore_exact')
          ?.getAttribute('aria-disabled'),
      ).toBeNull();
      expect(
        host
          .findByTestId(root, 'file-menu-action-ignore_extension')
          ?.getAttribute('aria-disabled'),
      ).toBeNull();
      expect(
        host
          .findByTestId(root, 'file-menu-action-ignore_directory')
          ?.getAttribute('aria-disabled'),
      ).toBeNull();

      host.dispatchEvent(
        host.findByTestId(root, 'file-menu-action-ignore_exact')!,
        'click',
      );
      await flushMicrotasks();
      expect(ignoreReqs).toHaveLength(1);
      expect(validateAppendGitignoreRequest(ignoreReqs[0]).ok).toBe(true);
      expect(ignoreReqs[0].expectedRule).toBe('/logs/raw.log');

      // Discard 确认框
      host.dispatchEvent(pureRow, 'contextmenu', {
        clientX: 100,
        clientY: 100,
        preventDefault() {},
      });
      flushSync();
      host.dispatchEvent(
        host.findByTestId(root, 'file-menu-action-discard')!,
        'click',
      );
      await flushMicrotasks();
      flushSync();

      expect(
        host.findByTestId(root, 'file-discard-untracked-section'),
      ).not.toBeNull();
      expect(
        host.findByTestId(root, 'file-discard-tracked-section'),
      ).toBeNull();
      host.dispatchEvent(
        host.findByTestId(root, 'file-discard-confirm-btn')!,
        'click',
      );
      await flushMicrotasks();
      flushSync();
      expect(discardReqs).toHaveLength(1);
      expect(validateDiscardFilesRequest(discardReqs[0]).ok).toBe(true);

      // 2. Deleted/Untracked（git rm --cached 混合态）：允许三种 Ignore；Discard 归入废纸篓并明确展示混合态提示，绝不误报已追踪还原
      const mixedRow = rows.find(
        (r) => r.getAttribute('data-repo-path') === 'cache/kept.tmp',
      )!;
      host.dispatchEvent(mixedRow, 'contextmenu', {
        clientX: 100,
        clientY: 140,
        preventDefault() {},
      });
      flushSync();
      expect(
        host
          .findByTestId(root, 'file-menu-action-ignore_exact')
          ?.getAttribute('aria-disabled'),
      ).toBeNull();

      host.dispatchEvent(
        host.findByTestId(root, 'file-menu-action-discard')!,
        'click',
      );
      await flushMicrotasks();
      flushSync();

      expect(
        host.findByTestId(root, 'file-discard-untracked-section'),
      ).not.toBeNull();
      expect(
        host.findByTestId(root, 'file-discard-tracked-section'),
      ).toBeNull();
      const mixedNote = host.findByTestId(
        root,
        'file-discard-mixed-state-note',
      );
      expect(mixedNote).not.toBeNull();
      expect(readNodeText(mixedNote!)).toContain('Index 已删除');
      expect(readNodeText(mixedNote!)).toContain('移入系统废纸篓');

      host.dispatchEvent(
        host.findByTestId(root, 'file-discard-confirm-btn')!,
        'click',
      );
      await flushMicrotasks();
      flushSync();
      expect(discardReqs).toHaveLength(2);
      expect(validateDiscardFilesRequest(discardReqs[1]).ok).toBe(true);
      expect(discardReqs[1].paths).toEqual(['cache/kept.tmp']);

      // 3. 已追踪修改文件：三种 Ignore 仍禁用并给出 git rm --cached 保护提示
      const trackedRow = rows.find(
        (r) => r.getAttribute('data-repo-path') === 'src/tracked.ts',
      )!;
      host.dispatchEvent(trackedRow, 'contextmenu', {
        clientX: 100,
        clientY: 180,
        preventDefault() {},
      });
      flushSync();
      expect(
        host.findByTestId(root, 'file-menu-ignore-tracked-notice'),
      ).not.toBeNull();
      expect(
        host
          .findByTestId(root, 'file-menu-action-ignore_exact')
          ?.getAttribute('aria-disabled'),
      ).toBe('true');

      unmount(mounted);
    } finally {
      restoreGlobals();
    }
  });

  it('Discard Prepare→Confirm 三节点严格校验版本与目标一致性：版本漂移或目标消失立即关闭确认框并作废凭据（P1-W2B-02）', async () => {
    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    try {
      const ClientFileList = await compileClientSvelteComponent<
        Record<string, unknown>
      >('src/components/working-copy/FileList.svelte', host.renderer);

      const trackedEntry = makeFileEntry({
        repoPath: 'src/edited.ts',
        indexStatus: 'Unmodified',
        worktreeStatus: 'Modified',
      });
      const svSig = fromStore(writable(3));
      const ivSig = fromStore(writable(2));
      const filesSig = fromStore(writable<FileStatusEntry[]>([trackedEntry]));

      let prepareReturnSv = 8;
      let prepareReturnIv = 4;
      const discardReqs: DiscardFilesRequest[] = [];
      const refreshCalls: Array<{ repoId?: string }> = [];

      const root = host.createHostRoot();
      const mounted = mount(ClientFileList, {
        target: root,
        renderer: host.renderer,
        props: {
          repoId: 'repo-12b3',
          worktreePath: '/workspace/turret-demo',
          get stateVersion() {
            return svSig.current;
          },
          get indexVersion() {
            return ivSig.current;
          },
          get files() {
            return filesSig.current;
          },
          onPrepareDiscardFiles: async (
            req: PrepareDiscardFilesRequest,
          ): Promise<PrepareDiscardFilesResponse> => ({
            repoId: req.repoId,
            stateVersion: prepareReturnSv,
            indexVersion: prepareReturnIv,
            expectedTargets: req.paths.map((p) => ({
              repoPath: p,
              kind: 'RegularFile',
              contentSha256: TEST_SHA256,
              byteLen: 42,
              identityToken: '1:0:9001',
              preparationToken: TEST_PREP_TOKEN,
            })),
          }),
          onDiscardFiles: async (req: DiscardFilesRequest) => {
            discardReqs.push(req);
            return {
              snapshot: makeSnapshot({ stateVersion: 9, indexVersion: 4 }),
              results: [{ repoPath: 'src/edited.ts', kind: 'RestoredTracked' }],
            };
          },
          onRequestRefresh: async (ctx?: { repoId: string }) => {
            refreshCalls.push({ repoId: ctx?.repoId });
            return true;
          },
        },
      });
      flushSync();

      // 节点 1：界面 3/2，Prepare 返回 8/4（版本漂移）-> 拒绝打开确认框、作废凭据、触发刷新、零写入
      const row = host.findByTestId(root, 'file-list-file-row')!;
      host.dispatchEvent(row, 'contextmenu', {
        clientX: 100,
        clientY: 100,
        preventDefault() {},
      });
      flushSync();
      host.dispatchEvent(
        host.findByTestId(root, 'file-menu-action-discard')!,
        'click',
      );
      await flushMicrotasks();
      flushSync();

      expect(host.findByTestId(root, 'file-discard-dialog')).toBeNull();
      expect(discardReqs).toHaveLength(0);
      expect(refreshCalls).toHaveLength(1);
      expect(
        readNodeText(host.findByTestId(root, 'file-menu-feedback')!),
      ).toContain('不一致');

      // 节点 2：界面 3/2，Prepare 返回 3/2 正常打开确认框；随后同仓快照推进到 4/2 且目标文件消失 -> 自动关闭确认框
      prepareReturnSv = 3;
      prepareReturnIv = 2;
      host.dispatchEvent(row, 'contextmenu', {
        clientX: 100,
        clientY: 100,
        preventDefault() {},
      });
      flushSync();
      host.dispatchEvent(
        host.findByTestId(root, 'file-menu-action-discard')!,
        'click',
      );
      await flushMicrotasks();
      flushSync();
      expect(host.findByTestId(root, 'file-discard-dialog')).not.toBeNull();

      svSig.current = 4;
      filesSig.current = [];
      flushSync();
      expect(host.findByTestId(root, 'file-discard-dialog')).toBeNull();
      expect(discardReqs).toHaveLength(0);

      // 纯一致性校验函数覆盖目标类型与版本漂移拦截
      const driftCheck = validatePreparedDiscardConsistency({
        repoId: 'repo-12b3',
        capturedStateVersion: 3,
        capturedIndexVersion: 2,
        capturedEntries: [trackedEntry],
        currentStateVersion: 3,
        currentIndexVersion: 2,
        currentFiles: [trackedEntry],
        prepared: {
          repoId: 'repo-12b3',
          stateVersion: 4,
          indexVersion: 2,
          expectedTargets: [
            {
              repoPath: 'src/edited.ts',
              kind: 'RegularFile',
              contentSha256: TEST_SHA256,
              byteLen: 10,
              identityToken: '1:0:1',
              preparationToken: TEST_PREP_TOKEN,
            },
          ],
        },
      });
      expect(driftCheck.ok).toBe(false);

      unmount(mounted);
    } finally {
      restoreGlobals();
    }
  });

  it('FileList 菜单异步结果按仓库会话代次完全隔离（A→B 不阻塞、A→B→A 过滤旧 A），且生产接线无重复 onSnapshotApplied（P1-W2B-05）', async () => {
    const slotBindingsSrc = fs.readFileSync(
      path.join(REPO_ROOT, 'src/app/shell-slot-bindings.ts'),
      'utf8',
    );
    expect(slotBindingsSrc).not.toContain(
      'onSnapshotApplied: repoPipeline.handleIncomingSnapshot',
    );

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    try {
      const ClientFileList = await compileClientSvelteComponent<
        Record<string, unknown>
      >('src/components/working-copy/FileList.svelte', host.renderer);

      const discardGateA = createDeferred<DiscardFilesResponse>();
      const repoIdSig = fromStore(writable<string | null>('repo-A'));
      const genSig = fromStore(writable(1));
      const filesSig = fromStore(
        writable<FileStatusEntry[]>([
          makeFileEntry({
            repoPath: 'src/a.ts',
            indexStatus: 'Unmodified',
            worktreeStatus: 'Modified',
          }),
        ]),
      );
      const appliedSnapshots: RepoSnapshot[] = [];
      const stagedCalls: string[][] = [];

      const root = host.createHostRoot();
      const mounted = mount(ClientFileList, {
        target: root,
        renderer: host.renderer,
        props: {
          get repoId() {
            return repoIdSig.current;
          },
          get selectionGeneration() {
            return genSig.current;
          },
          get files() {
            return filesSig.current;
          },
          stateVersion: 5,
          indexVersion: 2,
          onStagePaths: async (paths: string[]) => {
            stagedCalls.push(paths);
          },
          onPrepareDiscardFiles: async (req: PrepareDiscardFilesRequest) => ({
            repoId: req.repoId,
            stateVersion: 5,
            indexVersion: 2,
            expectedTargets: req.paths.map((p) => ({
              repoPath: p,
              kind: 'RegularFile' as const,
              contentSha256: TEST_SHA256,
              byteLen: 10,
              identityToken: '1:0:1',
              preparationToken: TEST_PREP_TOKEN,
            })),
          }),
          onDiscardFiles: async () => await discardGateA.promise,
          onSnapshotApplied: (snap: RepoSnapshot) => {
            appliedSnapshots.push(snap);
          },
        },
      });
      flushSync();

      // 1. A 仓发起 Discard 并点击确认（保持在途挂起）
      host.dispatchEvent(
        host.findByTestId(root, 'file-list-file-row')!,
        'contextmenu',
        { clientX: 80, clientY: 80, preventDefault() {} },
      );
      flushSync();
      host.dispatchEvent(
        host.findByTestId(root, 'file-menu-action-discard')!,
        'click',
      );
      await flushMicrotasks();
      flushSync();
      host.dispatchEvent(
        host.findByTestId(root, 'file-discard-confirm-btn')!,
        'click',
      );
      flushSync();

      // 2. 切至 B 仓：B 仓右键菜单 Stage 必须可用（不被 A 仓在途阻塞）
      repoIdSig.current = 'repo-B';
      genSig.current = 2;
      filesSig.current = [
        makeFileEntry({
          repoPath: 'src/b.ts',
          indexStatus: 'Unmodified',
          worktreeStatus: 'Modified',
        }),
      ];
      flushSync();

      host.dispatchEvent(
        host.findByTestId(root, 'file-list-file-row')!,
        'contextmenu',
        { clientX: 80, clientY: 80, preventDefault() {} },
      );
      flushSync();
      const stageB = host.findByTestId(root, 'file-menu-action-stage')!;
      expect(stageB.getAttribute('aria-disabled')).toBeNull();
      host.dispatchEvent(stageB, 'click');
      await flushMicrotasks();
      expect(stagedCalls).toEqual([['src/b.ts']]);

      // 3. A → B → A 切回（新代次 3）：旧 A 的 Discard 延迟完成绝不触发 onSnapshotApplied 也不污染新 A 反馈
      repoIdSig.current = 'repo-A';
      genSig.current = 3;
      filesSig.current = [
        makeFileEntry({
          repoPath: 'src/a.ts',
          indexStatus: 'Unmodified',
          worktreeStatus: 'Modified',
        }),
      ];
      flushSync();

      discardGateA.resolve({
        snapshot: makeSnapshot({ repoId: 'repo-A', stateVersion: 6 }),
        results: [{ repoPath: 'src/a.ts', kind: 'RestoredTracked' }],
      });
      await flushMicrotasks();
      flushSync();

      expect(appliedSnapshots).toHaveLength(0);
      expect(host.findByTestId(root, 'file-menu-feedback')).toBeNull();

      // 4. A 仓异步 Stage 失败与 Copy Path 在途时切仓，迟到结果绝不污染 B 仓反馈
      const stageFailGateA = createDeferred<void>();
      const copyGateA = createDeferred<void>();
      const rootIso = host.createHostRoot();
      const repoIsoSig = fromStore(writable<string | null>('repo-A'));
      const genIsoSig = fromStore(writable(1));
      const filesIsoSig = fromStore(
        writable<FileStatusEntry[]>([
          makeFileEntry({
            repoPath: 'src/a.ts',
            indexStatus: 'Unmodified',
            worktreeStatus: 'Modified',
          }),
        ]),
      );
      const mountedIso = mount(ClientFileList, {
        target: rootIso,
        renderer: host.renderer,
        props: {
          get repoId() {
            return repoIsoSig.current;
          },
          get selectionGeneration() {
            return genIsoSig.current;
          },
          get files() {
            return filesIsoSig.current;
          },
          worktreePath: '/workspace/a',
          onStagePaths: async () => await stageFailGateA.promise,
          writeClipboardText: async () => await copyGateA.promise,
        },
      });
      flushSync();

      host.dispatchEvent(
        host.findByTestId(rootIso, 'file-list-file-row')!,
        'contextmenu',
        { clientX: 60, clientY: 60, preventDefault() {} },
      );
      flushSync();
      host.dispatchEvent(
        host.findByTestId(rootIso, 'file-menu-action-stage')!,
        'click',
      );
      flushSync();
      host.dispatchEvent(
        host.findByTestId(rootIso, 'file-list-file-row')!,
        'contextmenu',
        { clientX: 60, clientY: 60, preventDefault() {} },
      );
      flushSync();
      host.dispatchEvent(
        host.findByTestId(rootIso, 'file-menu-action-copy_relative_path')!,
        'click',
      );
      flushSync();

      // 切换至 B 仓
      repoIsoSig.current = 'repo-B';
      genIsoSig.current = 2;
      filesIsoSig.current = [
        makeFileEntry({
          repoPath: 'src/b.ts',
          indexStatus: 'Unmodified',
          worktreeStatus: 'Modified',
        }),
      ];
      flushSync();

      stageFailGateA.reject({
        code: 'GitCliFailed',
        message: 'A 仓暂存失败迟到',
        retryable: false,
        details: null,
      } satisfies CommandError);
      copyGateA.resolve();
      await flushMicrotasks();
      flushSync();

      expect(host.findByTestId(rootIso, 'file-menu-feedback')).toBeNull();
      unmount(mountedIso);

      // 5. FileList 侧 Discard 返回 refreshFailed=true 且补偿刷新失败：提示手动刷新并在恢复前阻断写操作（P1-W2B-07）
      const rootRec = host.createHostRoot();
      const svRecSig = fromStore(writable(5));
      const mountedRec = mount(ClientFileList, {
        target: rootRec,
        renderer: host.renderer,
        props: {
          repoId: 'repo-rec',
          get stateVersion() {
            return svRecSig.current;
          },
          indexVersion: 2,
          files: [
            makeFileEntry({
              repoPath: 'src/rec.ts',
              indexStatus: 'Unmodified',
              worktreeStatus: 'Modified',
            }),
          ],
          onStagePaths: async () => {},
          onPrepareDiscardFiles: async (req: PrepareDiscardFilesRequest) => ({
            repoId: req.repoId,
            stateVersion: 5,
            indexVersion: 2,
            expectedTargets: req.paths.map((p) => ({
              repoPath: p,
              kind: 'RegularFile' as const,
              contentSha256: TEST_SHA256,
              byteLen: 10,
              identityToken: '1:0:1',
              preparationToken: TEST_PREP_TOKEN,
            })),
          }),
          onDiscardFiles: async (): Promise<DiscardFilesResponse> => ({
            snapshot: makeSnapshot({ repoId: 'repo-rec', stateVersion: 5 }),
            results: [{ repoPath: 'src/rec.ts', kind: 'RestoredTracked' }],
            refreshFailed: true,
            refreshError: '工作区重扫失败',
          }),
          onRequestRefresh: async () => ({
            ok: false,
            error: { message: '手动刷新前补偿重扫仍失败' },
          }),
        },
      });
      flushSync();

      host.dispatchEvent(
        host.findByTestId(rootRec, 'file-list-file-row')!,
        'contextmenu',
        { clientX: 60, clientY: 60, preventDefault() {} },
      );
      flushSync();
      host.dispatchEvent(
        host.findByTestId(rootRec, 'file-menu-action-discard')!,
        'click',
      );
      await flushMicrotasks();
      flushSync();
      host.dispatchEvent(
        host.findByTestId(rootRec, 'file-discard-confirm-btn')!,
        'click',
      );
      await flushMicrotasks();
      flushSync();

      const recFb = host.findByTestId(rootRec, 'file-menu-feedback')!;
      expect(recFb.getAttribute('data-feedback-level')).toBe('error');
      expect(readNodeText(recFb)).toContain('自动补偿刷新失败');
      expect(readNodeText(recFb)).toContain('手动刷新前补偿重扫仍失败');

      // 恢复完成前右键菜单写动作被禁用阻断重复提交
      host.dispatchEvent(
        host.findByTestId(rootRec, 'file-list-file-row')!,
        'contextmenu',
        { clientX: 60, clientY: 60, preventDefault() {} },
      );
      flushSync();
      expect(
        host
          .findByTestId(rootRec, 'file-menu-action-discard')
          ?.getAttribute('aria-disabled'),
      ).toBe('true');

      // 快照版本推进后恢复阻断解除
      svRecSig.current = 6;
      flushSync();
      expect(
        host
          .findByTestId(rootRec, 'file-menu-action-discard')
          ?.getAttribute('aria-disabled'),
      ).toBeNull();
      unmount(mountedRec);

      unmount(mounted);
    } finally {
      restoreGlobals();
    }
  });

  it('FileDiscardDialog 模态焦点循环与背景拦截，以及外部编辑器菜单消费 pendingEditorPath 防重入（P2-W2B-02 / P2-W2B-06）', async () => {
    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    try {
      const ClientFileList = await compileClientSvelteComponent<
        Record<string, unknown>
      >('src/components/working-copy/FileList.svelte', host.renderer);

      const pendingEditorSig = fromStore(writable<string | null>('src/a.ts'));
      const openEditorCalls: string[] = [];
      const stageCalls: string[][] = [];

      const root = host.createHostRoot();
      const mounted = mount(ClientFileList, {
        target: root,
        renderer: host.renderer,
        props: {
          repoId: 'repo-12b3',
          worktreePath: '/workspace/turret-demo',
          stateVersion: 5,
          indexVersion: 2,
          get pendingEditorPath() {
            return pendingEditorSig.current;
          },
          files: [
            makeFileEntry({
              repoPath: 'src/a.ts',
              indexStatus: 'Unmodified',
              worktreeStatus: 'Modified',
            }),
          ],
          onStagePaths: (paths: string[]) => {
            stageCalls.push(paths);
          },
          onOpenInEditor: (p: string) => {
            openEditorCalls.push(p);
          },
          onPrepareDiscardFiles: async (req: PrepareDiscardFilesRequest) => ({
            repoId: req.repoId,
            stateVersion: 5,
            indexVersion: 2,
            expectedTargets: req.paths.map((p) => ({
              repoPath: p,
              kind: 'RegularFile' as const,
              contentSha256: TEST_SHA256,
              byteLen: 10,
              identityToken: '1:0:1',
              preparationToken: TEST_PREP_TOKEN,
            })),
          }),
        },
      });
      flushSync();

      // 1. pendingEditorPath 正在打开 src/a.ts 时：右键菜单禁用外部编辑器项并提示「正在打开…」
      const row = host.findByTestId(root, 'file-list-file-row')!;
      host.dispatchEvent(row, 'contextmenu', {
        clientX: 80,
        clientY: 80,
        preventDefault() {},
      });
      flushSync();
      const editorItem = host.findByTestId(
        root,
        'file-menu-action-open_in_editor',
      )!;
      expect(editorItem.getAttribute('aria-disabled')).toBe('true');
      expect(readNodeText(editorItem)).toContain('正在打开');
      host.dispatchEvent(editorItem, 'click');
      await flushMicrotasks();
      expect(openEditorCalls).toHaveLength(0);

      // 解除 pendingEditorPath 后再打开 Discard 确认框：弹框打开期间背景复选框/右键被拦截
      pendingEditorSig.current = null;
      flushSync();
      host.dispatchEvent(
        host.findByTestId(root, 'file-menu-action-discard')!,
        'click',
      );
      await flushMicrotasks();
      flushSync();

      const dialog = host.findByTestId(root, 'file-discard-dialog')!;
      expect(dialog).not.toBeNull();
      // 确认框内不再无条件承诺“将完整保留原文件”
      expect(readNodeText(dialog)).not.toContain('将完整保留原文件');

      // 背景复选框点击被拦截
      const checkbox = host.findByTestId(root, 'file-list-checkbox')!;
      host.dispatchEvent(checkbox, 'click', { stopPropagation() {} });
      await flushMicrotasks();
      expect(stageCalls).toHaveLength(0);

      // Tab 焦点循环不逸出弹框
      let activeEl: unknown = host.findByTestId(
        root,
        'file-discard-confirm-btn',
      )!;
      const closeBtn = host.findByTestId(root, 'file-discard-close-btn')!;
      const cancelBtn = host.findByTestId(root, 'file-discard-cancel-btn')!;
      const confirmBtn = host.findByTestId(root, 'file-discard-confirm-btn')!;
      for (const el of [closeBtn, cancelBtn, confirmBtn]) {
        Reflect.set(el, 'focus', () => {
          activeEl = el;
        });
      }
      const docObj = (globalThis as { document?: object }).document;
      if (docObj) {
        Object.defineProperty(docObj, 'activeElement', {
          configurable: true,
          get: () => activeEl,
        });
      }
      host.dispatchEvent(dialog, 'keydown', {
        key: 'Tab',
        shiftKey: false,
        preventDefault() {},
        stopPropagation() {},
      });
      expect(activeEl).toBe(closeBtn);

      host.dispatchEvent(cancelBtn, 'click');
      flushSync();
      expect(host.findByTestId(root, 'file-discard-dialog')).toBeNull();

      unmount(mounted);
    } finally {
      restoreGlobals();
    }
  });
});

describe('12B.3 UncertainOutcome、复制路径边界、UTF-8 BOM 与目录对齐、样式对比度与红线自检（P2-W2B-03/04/05/07/08）', () => {
  it('UncertainOutcome 与 pendingPaths[].trashedPath 准确区分展示（P2-W2B-03）', async () => {
    const uncertainFb = formatDiscardFilesResponseFeedback({
      snapshot: makeSnapshot({ stateVersion: 9 }),
      results: [],
      partialFailure: true,
      pendingPaths: [
        {
          repoPath: 'tmp/uncertain.log',
          reason: 'UncertainOutcome',
          trashedPath: '/Users/dev/.Trash/uncertain.log',
        },
        {
          repoPath: 'tmp/skipped.log',
          reason: 'SkippedAfterFailure',
        },
      ],
      errorMessage: '已收到系统回收回执但最终状态校验失败',
    });
    expect(uncertainFb.level).toBe('error');
    expect(uncertainFb.outcomeKind).toBe('uncertain_needs_recovery');
    expect(uncertainFb.title).toContain('结果不确定');
    expect(uncertainFb.message).toContain('/Users/dev/.Trash/uncertain.log');
    expect(uncertainFb.message).toContain('结果不确定');
    expect(uncertainFb.nextStep).toContain('核对');
    expect(uncertainFb.nextStep).not.toContain('未被永久删除');

    const definiteFailFb = formatDiscardFilesResponseFeedback({
      snapshot: makeSnapshot({ stateVersion: 9 }),
      results: [{ repoPath: 'src/a.ts', kind: 'RestoredTracked' }],
      partialFailure: true,
      pendingPaths: [{ repoPath: 'tmp/locked.bin', reason: 'Failed' }],
    });
    expect(definiteFailFb.outcomeKind).toBe('partial_failure');
    expect(definiteFailFb.message).toContain('已确认未移动');

    // 混合目标视图与过期执行单测
    const mixedEntries = [
      makeFileEntry({ repoPath: 'src/tracked.ts', worktreeStatus: 'Modified' }),
      makeFileEntry({
        repoPath: 'tmp/dir',
        indexStatus: 'Untracked',
        worktreeStatus: 'Untracked',
      }),
    ];
    const mixedViews = buildFileDiscardTargetViews({
      repoId: 'repo-12b3',
      capturedStateVersion: 5,
      capturedIndexVersion: 2,
      paths: ['src/tracked.ts', 'tmp/dir'],
      entries: mixedEntries,
      entryFingerprints: buildFileEntryDiscardFingerprints(mixedEntries),
      prepared: {
        repoId: 'repo-12b3',
        stateVersion: 5,
        indexVersion: 2,
        expectedTargets: [
          {
            repoPath: 'src/tracked.ts',
            kind: 'RegularFile',
            contentSha256: TEST_SHA256,
            byteLen: 10,
            identityToken: '1:0:1',
            preparationToken: TEST_PREP_TOKEN,
          },
          {
            repoPath: 'tmp/dir',
            kind: 'Directory',
            contentSha256: TEST_SHA256,
            identityToken: '1:0:2',
            directoryEntries: ['tmp/dir/a.txt'],
            preparationToken: TEST_PREP_TOKEN,
          },
        ],
      },
    });
    expect(mixedViews[0].isUntracked).toBe(false);
    expect(mixedViews[1].isUntracked).toBe(true);

    const stalePrep = await runPrepareDiscardStep({
      repoId: 'repo-12b3',
      entries: [makeFileEntry()],
      capturedStateVersion: 5,
      capturedIndexVersion: 2,
      prepareExecutor: async () => {
        throw {
          code: 'StaleState',
          message: '文件已被外部修改',
          retryable: false,
          details: null,
        } satisfies CommandError;
      },
    });
    expect(stalePrep.ok).toBe(false);
    if (!stalePrep.ok) {
      expect(stalePrep.feedback.needsRefresh).toBe(true);
    }

    const appEntry = makeFileEntry();
    const expiredExec = await runConfirmDiscardStep({
      pending: {
        repoId: 'repo-12b3',
        capturedStateVersion: 5,
        capturedIndexVersion: 2,
        paths: ['src/app.ts'],
        entries: [appEntry],
        entryFingerprints: buildFileEntryDiscardFingerprints([appEntry]),
        prepared: {
          repoId: 'repo-12b3',
          stateVersion: 5,
          indexVersion: 2,
          expectedTargets: [
            {
              repoPath: 'src/app.ts',
              kind: 'RegularFile',
              contentSha256: TEST_SHA256,
              byteLen: 10,
              identityToken: '1:0:1',
              preparationToken: TEST_PREP_TOKEN,
            },
          ],
        },
      },
      discardExecutor: async () => {
        throw {
          code: 'StaleState',
          message: 'Discard 准备代次凭据已过期',
          retryable: false,
          details: null,
        } satisfies CommandError;
      },
    });
    expect(expiredExec.ok).toBe(false);
    if (!expiredExec.ok) {
      expect(expiredExec.feedback.needsRefresh).toBe(true);
    }
  });

  it('复制路径保留首尾空格、gitraw:20、POSIX 含反斜杠根目录，并拒绝非 UTF-8 有损复制（P2-W2B-04）', async () => {
    // 1. 首尾空格完整保留
    const paddedEntry = makeFileEntry({ repoPath: ' a.log ' });
    expect(
      resolveFileMenuCopyPaths(paddedEntry, '/Users/dev/turret', 'posix'),
    ).toMatchObject({
      relativePath: ' a.log ',
      absolutePath: '/Users/dev/turret/ a.log ',
    });

    // 2. 单空格文件 gitraw:20 完整复制为 " "
    const singleSpaceEntry = makeFileEntry({
      repoPath: 'gitraw:20',
      displayPath: ' ',
    });
    expect(
      resolveFileMenuCopyPaths(singleSpaceEntry, '/Users/dev/turret', 'posix'),
    ).toMatchObject({
      relativePath: ' ',
      absolutePath: '/Users/dev/turret/ ',
    });

    // 3. POSIX 根目录包含字面反斜杠，绝不误判为 Windows 分隔符
    const normalEntry = makeFileEntry({ repoPath: 'src/utils/path.ts' });
    expect(
      resolveFileMenuCopyPaths(normalEntry, '/tmp/a\\b', 'posix'),
    ).toMatchObject({
      relativePath: 'src/utils/path.ts',
      absolutePath: '/tmp/a\\b/src/utils/path.ts',
    });

    // 4. Windows 根目录正常用反斜杠拼接
    expect(
      resolveFileMenuCopyPaths(normalEntry, 'C:\\repos\\turret\\', 'windows'),
    ).toMatchObject({
      relativePath: 'src/utils/path.ts',
      absolutePath: 'C:\\repos\\turret\\src\\utils\\path.ts',
    });

    // 5. 非 UTF-8 原始字节路径禁止静默有损复制并给出中文说明
    const nonUtf8Entry = makeFileEntry({
      repoPath: 'gitraw:80ff',
      displayPath: '',
    });
    const nonUtf8Paths = resolveFileMenuCopyPaths(
      nonUtf8Entry,
      '/Users/dev/turret',
      'posix',
    );
    expect(nonUtf8Paths.relativePath).toBeNull();
    expect(nonUtf8Paths.absolutePath).toBeNull();
    expect(nonUtf8Paths.relativeDisabledReason).toContain('非 UTF-8');

    const copied: string[] = [];
    const nonUtf8Copy = await copyFilePathToClipboard({
      entry: nonUtf8Entry,
      kind: 'relative',
      worktreePath: '/Users/dev/turret',
      pathPlatform: 'posix',
      writeClipboardText: (text) => {
        copied.push(text);
      },
    });
    expect(nonUtf8Copy.ok).toBe(false);
    expect(copied).toHaveLength(0);
    expect(nonUtf8Copy.feedback.message).toContain('非 UTF-8');

    // 6. 剪贴板写入成功与失败反馈
    const okCopy = await copyFilePathToClipboard({
      entry: paddedEntry,
      kind: 'relative',
      pathPlatform: 'posix',
      writeClipboardText: (text) => {
        copied.push(text);
      },
    });
    expect(okCopy.ok).toBe(true);
    expect(copied).toEqual([' a.log ']);

    const failCopy = await copyFilePathToClipboard({
      entry: normalEntry,
      kind: 'relative',
      writeClipboardText: async () => {
        throw new Error('clipboard permission denied');
      },
    });
    expect(failCopy.ok).toBe(false);
    expect(failCopy.feedback.message).toContain('无法写入剪贴板');
  });

  it('gitignoreRuleModel 保留 UTF-8 BOM（gitraw:efbbbf61092e7473 金样）并按可信目录类型对齐规则（P2-W2B-05）', async () => {
    // 1. UTF-8 BOM + TAB 字节级金样与 Rust gitignore.rs 100% 一致
    expect(
      buildGitignoreRuleForPlatform(
        'gitraw:efbbbf61092e7473',
        'ExactPath',
        false,
        'posix',
      ),
    ).toEqual({ ok: true, rule: '/\uFEFFa\t.ts' });
    expect(
      buildGitignoreRuleForPlatform(
        'gitraw:efbbbf61092e7473',
        'Extension',
        false,
        'posix',
      ),
    ).toEqual({ ok: true, rule: '*.ts' });

    const bomEntry = makeFileEntry({
      repoPath: 'gitraw:efbbbf61092e7473',
      displayPath: '\uFEFFa\t.ts',
      indexStatus: 'Untracked',
      worktreeStatus: 'Untracked',
    });
    const bomReq = buildAppendGitignoreRequestForEntry({
      repoId: 'repo-12b3',
      entry: bomEntry,
      mode: 'ExactPath',
      operationId: 'op-bom-1',
      expectedStateVersion: 5,
      expectedIndexVersion: 2,
      pathPlatform: 'posix',
    });
    expect(bomReq.ok).toBe(true);
    if (bomReq.ok) {
      expect(bomReq.request.expectedRule).toBe('/\uFEFFa\t.ts');
      expect(validateAppendGitignoreRequest(bomReq.request).ok).toBe(true);
    }

    // 2. 尾斜杠目录条目自动识别为目录（expectedIsDirectory: true，禁用 Extension）
    const nestedDirEntry = makeFileEntry({
      repoPath: 'subrepo/',
      displayPath: 'subrepo/',
      indexStatus: 'Untracked',
      worktreeStatus: 'Untracked',
    });
    const dirEval = evaluateIgnoreRuleOptions(nestedDirEntry, {
      pathPlatform: 'posix',
    });
    expect(dirEval.targetKind).toBe('directory');
    expect(dirEval.isDirectory).toBe(true);
    expect(dirEval.options.ExactPath.available).toBe(true);
    expect(dirEval.options.ExactPath.expectedRule).toBe('/subrepo/');
    expect(dirEval.options.Extension.available).toBe(false);
    expect(dirEval.options.Directory.available).toBe(true);
    expect(dirEval.options.Directory.expectedRule).toBe('/subrepo/');

    const dirReq = buildAppendGitignoreRequestForEntry({
      repoId: 'repo-12b3',
      entry: nestedDirEntry,
      mode: 'ExactPath',
      operationId: 'op-dir-1',
      expectedStateVersion: 5,
      expectedIndexVersion: 2,
      pathPlatform: 'posix',
    });
    expect(dirReq.ok).toBe(true);
    if (dirReq.ok) {
      expect(dirReq.request.repoPath).toBe('subrepo');
      expect(dirReq.request.expectedIsDirectory).toBe(true);
      expect(dirReq.request.expectedRule).toBe('/subrepo/');
      expect(validateAppendGitignoreRequest(dirReq.request).ok).toBe(true);
    }

    // 3. 无法可靠判定目录类型（显式 unknown 或在列表中同时作为其他条目祖先前缀）：保守禁用全部三种 Ignore
    const ambiguousDirEntry = makeFileEntry({
      repoPath: 'vendor',
      indexStatus: 'Untracked',
      worktreeStatus: 'Untracked',
    });
    const childEntry = makeFileEntry({
      repoPath: 'vendor/lib.js',
      indexStatus: 'Untracked',
      worktreeStatus: 'Untracked',
    });
    const ambiguousEval = evaluateIgnoreRuleOptions(ambiguousDirEntry, {
      siblingEntries: [ambiguousDirEntry, childEntry],
      pathPlatform: 'posix',
    });
    expect(ambiguousEval.targetKind).toBe('unknown');
    expect(ambiguousEval.options.ExactPath.available).toBe(false);
    expect(ambiguousEval.options.Extension.available).toBe(false);
    expect(ambiguousEval.options.Directory.available).toBe(false);

    const unknownRun = await runAppendGitignoreAction({
      repoId: 'repo-12b3',
      entry: ambiguousDirEntry,
      mode: 'ExactPath',
      stateVersion: 5,
      indexVersion: 2,
      targetKind: 'unknown',
    });
    expect(unknownRun.ok).toBe(false);

    // 4. 常规转义与 alreadyPresent 反馈保持 100% 回归通过
    expect(
      buildGitignoreRuleForPlatform('dir\\a [1]\\b*.txt', 'ExactPath', false, 'windows'),
    ).toEqual({ ok: true, rule: '/dir/a \\[1\\]/b\\*.txt' });
    expect(
      buildGitignoreRuleForPlatform('Src\\Tracked.txt', 'ExactPath', false, 'posix'),
    ).toEqual({ ok: true, rule: '/Src\\\\Tracked.txt' });
    expect(escapeGitignoreLiteral('#note!', false)).toBe('\\#note!');
    expect(escapeGitignoreLiteral('!keep ', false)).toBe('\\!keep\\ ');

    const trackedEval = evaluateIgnoreRuleOptions(
      makeFileEntry({
        repoPath: 'src/tracked.ts',
        indexStatus: 'Unmodified',
        worktreeStatus: 'Modified',
      }),
    );
    expect(trackedEval.trackedNotice).toBe(TRACKED_FILE_IGNORE_NOTICE);

    const alreadyFb = formatAppendGitignoreResponseFeedback({
      snapshot: makeSnapshot({ stateVersion: 6 }),
      rule: '*.log',
      alreadyPresent: true,
    });
    expect(alreadyFb.level).toBe('info');
    expect(alreadyFb.message).toContain('*.log');
  });

  it('右键拦截、视口定位、外部编辑器、Split 窄栏防裁切、危险按钮高对比度与红线静态自检（P2-W2B-07/08）', async () => {
    // 1. FileListRow 严禁含 data-allow-contextmenu，全局右键对文件行拦截
    const rowSource = fs.readFileSync(
      path.join(REPO_ROOT, 'src/components/working-copy/FileListRow.svelte'),
      'utf8',
    );
    expect(rowSource).not.toContain('data-allow-contextmenu');

    const globalPrevent = vi.fn();
    const fakeTarget: EventTarget & { closest: () => null } = {
      closest: () => null,
      addEventListener() {},
      removeEventListener() {},
      dispatchEvent: () => false,
    };
    expect(shouldAllowContextMenu(fakeTarget)).toBe(false);
    handleGlobalContextMenu({ target: fakeTarget, preventDefault: globalPrevent });
    expect(globalPrevent).toHaveBeenCalledTimes(1);

    // 2. 视口边界自动翻转与无 Reveal 项
    const pos = computeFileMenuPosition(
      { clientX: 1270, clientY: 790 },
      {
        viewportWidth: 1280,
        viewportHeight: 800,
        measuredWidth: 260,
        measuredHeight: 320,
        margin: 8,
      },
    );
    expect(pos).not.toBeNull();
    expect(pos!.flippedX).toBe(true);
    expect(pos!.flippedY).toBe(true);

    const menuModel = buildFileContextMenuModel({
      entry: makeFileEntry({
        repoPath: 'src/index.ts',
        indexStatus: 'Unmodified',
        worktreeStatus: 'Modified',
      }),
      hasActiveRepo: true,
      isBusy: false,
      isPending: false,
      worktreePath: '/workspace/turret-demo',
      hasStageHandler: true,
      hasUnstageHandler: true,
      hasDiscardHandler: true,
      hasIgnoreHandler: true,
      hasOpenInEditorHandler: true,
    });
    expect(menuModel.items.some((i) => i.id.includes('reveal'))).toBe(false);
    const menuHtml = render(FileMenu, {
      props: {
        contextMenu: {
          entry: makeFileEntry(),
          triggerRowId: 'file:src/app.ts',
          clientX: 40,
          clientY: 60,
        },
        items: menuModel.items,
        trackedIgnoreNotice: menuModel.ignoreEvaluation.trackedNotice,
        onAction: () => {},
        onKeyDown: () => {},
        onMenuElementChange: () => {},
      },
    }).body;
    expect(menuHtml).not.toMatch(/Reveal|Finder|Explorer/i);

    // 3. 外部编辑器打开
    const editorCalls: Array<{ command: string; args?: Record<string, unknown> }> =
      [];
    setIpcTransportAdapter({
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        editorCalls.push({ command, args });
        return { repoId: 'repo-12b3', path: 'src/index.ts', opened: true } as T;
      },
    });
    const openRes = await runOpenFileInEditorAction({
      repoId: 'repo-12b3',
      entry: makeFileEntry({ repoPath: 'src/index.ts' }),
    });
    expect(openRes.ok).toBe(true);
    expect(editorCalls[0]?.command).toBe('repo_open_in_editor');

    // 4. SplitDiff 窄栏（260px）头部收缩省略与隐藏次要元信息（P2-W2B-07）
    const splitSrc = fs.readFileSync(
      path.join(REPO_ROOT, 'src/components/diff-viewer/SplitDiff.svelte'),
      'utf8',
    );
    const appCss = fs.readFileSync(path.join(REPO_ROOT, 'src/app.css'), 'utf8');
    expect(splitSrc).toContain('container-name: split-diff-viewport');
    expect(splitSrc).toContain('text-overflow: ellipsis');
    expect(appCss).toContain('@container split-diff-viewport');

    // 5. 两个确认框危险按钮深浅主题高对比度校验（P2-W2B-08）
    const bgMatches = [...appCss.matchAll(/--btn-danger-bg:\s*(#[0-9a-fA-F]{6})/g)];
    const hoverBgMatches = [
      ...appCss.matchAll(/--btn-danger-hover-bg:\s*(#[0-9a-fA-F]{6})/g),
    ];
    const textMatches = [
      ...appCss.matchAll(/--btn-danger-text:\s*(#[0-9a-fA-F]{6})/g),
    ];
    expect(bgMatches).toHaveLength(3);
    expect(hoverBgMatches).toHaveLength(3);
    expect(textMatches).toHaveLength(3);
    for (let i = 0; i < 3; i += 1) {
      expect(
        hexContrastRatio(textMatches[i][1], bgMatches[i][1]),
      ).toBeGreaterThanOrEqual(4.5);
      expect(
        hexContrastRatio(textMatches[i][1], hoverBgMatches[i][1]),
      ).toBeGreaterThanOrEqual(4.5);
    }

    const fileDiscardSrc = fs.readFileSync(
      path.join(REPO_ROOT, 'src/components/working-copy/FileDiscardDialog.svelte'),
      'utf8',
    );
    const hunkDiscardSrc = fs.readFileSync(
      path.join(REPO_ROOT, 'src/components/diff-viewer/HunkDiscardDialog.svelte'),
      'utf8',
    );
    expect(fileDiscardSrc).toContain(
      '.file-discard-btn.file-discard-btn-danger:hover:not(:disabled)',
    );
    expect(hunkDiscardSrc).toContain(
      '.hunk-dialog-btn.hunk-dialog-btn-danger:hover:not(:disabled)',
    );

    // 6. 12B.3 源码零硬编码样式、零禁用断言与单换行结尾检查
    const svelteFiles = [
      'src/components/diff-viewer/HunkActions.svelte',
      'src/components/diff-viewer/HunkDiscardDialog.svelte',
      'src/components/working-copy/FileMenu.svelte',
      'src/components/working-copy/FileDiscardDialog.svelte',
    ];
    const tsFiles = [
      'src/components/diff-viewer/hunkActionsModel.ts',
      'src/components/working-copy/gitignoreRuleModel.ts',
      'src/components/working-copy/fileMenuModel.ts',
      'src/components/working-copy/fileMenuController.ts',
      'src/app/working-copy-m12-operations.ts',
    ];
    for (const relPath of [...svelteFiles, ...tsFiles]) {
      const content = fs.readFileSync(path.join(REPO_ROOT, relPath), 'utf8');
      expect(content, relPath).not.toMatch(/\bas\s+unknown\s+as\b/);
      expect(content, relPath).not.toMatch(/\bconsole\.(?:log|debug)\s*\(/);
      expect(content, relPath).not.toMatch(/@ts-(?:ignore|nocheck)\b/);
      expect(content, relPath).not.toMatch(/@tauri-apps\/api/);

      if (relPath.endsWith('.svelte')) {
        expect(content, relPath).not.toContain('{@const');
        const styleMatch = /<style[^>]*>([\s\S]*?)<\/style>/i.exec(content);
        expect(styleMatch, relPath).not.toBeNull();
        const styleBody = (styleMatch?.[1] ?? '').replace(/\/\*[\s\S]*?\*\//g, '');
        expect(styleBody, relPath).not.toMatch(/\b\d+(?:\.\d+)?(?:px|em)\b/);
        expect(styleBody, relPath).not.toMatch(/#[0-9a-fA-F]{3,8}\b/);
        expect(styleBody, relPath).not.toMatch(/\brgba?\s*\(/i);
      }
    }
  });
});

describe('12B.3 既有基础回归补充（Ignore Whitespace 程序拦截与错误校验）', () => {
  it('Ignore Whitespace 程序调用与 M1.2 控制器层硬拦截零 IPC 调用，hunkId/hunkIndex 失配拒绝', async () => {
    const ipcCalls: Array<{ command: string }> = [];
    const mockAdapter: IpcTransportAdapter = {
      async invoke<T>(command: string): Promise<T> {
        ipcCalls.push({ command });
        return makeSnapshot({ stateVersion: 5 }) as T;
      },
    };
    setIpcTransportAdapter(mockAdapter);

    const iwItems = buildHunkActionItems({
      basis: 'Unstaged',
      hunkTitle: '@@ -1,3 +1,4 @@',
      ignoreWhitespace: true,
      busy: false,
      pendingAction: null,
    });
    expect(iwItems.every((item) => item.disabled)).toBe(true);
    expect(iwItems[0].disabledReason).toBe(IGNORE_WHITESPACE_HUNK_BLOCK_MESSAGE);

    const iwRes = await executeHunkActionSafely({
      context: {
        repoId: 'repo-12b3',
        repoPath: 'src/demo.ts',
        displayPath: 'src/demo.ts',
        basis: 'Unstaged',
        ignoreWhitespace: true,
        sourceFingerprint: 'sha256:fp-iw',
        stateVersion: 3,
        indexVersion: 2,
      },
      target: {
        hunkId: 'hunk-0',
        hunkIndex: 0,
        title: '@@ -1,3 +1,4 @@ (hunk-0)',
        lineCount: 5,
        byteSize: 80,
      },
      action: 'Stage',
    });
    expect(iwRes.ok).toBe(false);
    expect(ipcCalls).toHaveLength(0);

    const mismatchRes = buildValidatedApplyHunkRequest({
      context: {
        repoId: 'repo-12b3',
        repoPath: 'src/demo.ts',
        displayPath: 'src/demo.ts',
        basis: 'Unstaged',
        ignoreWhitespace: false,
        sourceFingerprint: 'sha256:ok',
        stateVersion: 3,
        indexVersion: 2,
      },
      target: { hunkId: 'hunk-9', hunkIndex: 0 },
      action: 'Stage',
    });
    expect(mismatchRes.ok).toBe(false);
    if (!mismatchRes.ok) {
      expect(mismatchRes.reason).toBe('stale_selection');
    }
  });
});

/** 构造用于 R2/R3 回归测试的最小真实主壳装配（复用生产 ShellViewState / RepoOperationState / ShellDerivedState / ShellSlotBindings / RefsLoader / SyncOperations） */
function createProductionShellTestHarness(options?: {
  invokeRefreshRepoSnapshot?: (repoId: string) => Promise<RepoSnapshot>;
  useRealRefsLoader?: boolean;
  useRealSyncOperations?: boolean;
  createSyncChannel?: typeof createSyncOperationChannel;
}) {
  const ui = createShellViewState();
  ui.isShellMounted = true;
  const appFocusStore = createFocusStore({
    actions: actionsStore,
    deliveredWaves: APP_SHELL_DELIVERED_WAVES,
  });
  const repoOperationState = createRepoOperationState({
    setFocusBusy: (busy) => appFocusStore.setBusy(busy),
  });
  const activity = makeRecordingActivityController();
  const emptyActivityState: ActivityControllerState = {
    tasks: [],
    selectedTaskId: null,
    repoConflictTracking: new Map(),
    summary: {
      runningCount: 0,
      conflictCount: 0,
      pendingContinueCount: 0,
      failedCount: 0,
      completedCount: 0,
      cancelledCount: 0,
      totalCount: 0,
      activeTitle: null,
      hasRunning: false,
      hasConflict: false,
      hasPendingContinue: false,
      hasFailure: false,
    },
    activeSubscriptionCount: 0,
    disposed: false,
  };
  const aiConfigControllerStub: Pick<
    AppAiConfigController,
    | 'getState'
    | 'evaluateReadiness'
    | 'bootstrap'
    | 'syncRuntimeConfig'
    | 'clearBackendConfig'
    | 'getLastSyncedFingerprint'
  > = {
    getState: () => ui.aiConfigState,
    evaluateReadiness: () => ({ configured: false, reason: '未配置 AI' }),
    bootstrap: async () => ({ ok: true, synced: false, cleared: false }),
    syncRuntimeConfig: async () => false,
    clearBackendConfig: async () => false,
    getLastSyncedFingerprint: () => null,
  };

  const shellDerived = createShellDerivedState({
    ui,
    repoOperationState,
    aiConfigController: aiConfigControllerStub as AppAiConfigController,
    getActivityState: () => emptyActivityState,
    getWindowLabelProp: () => 'main',
    getResolvePreviewProp: () => undefined,
    getReleasePreviewProp: () => undefined,
    defaultResolvePreview: async () => null,
    defaultReleasePreview: async () => {},
    deriveDefaultBookmarkName: (p) => p.split('/').pop() ?? p,
  });

  const isSameActiveRepoSession = (
    targetRepoId: string,
    capturedGen: number,
  ): boolean => ui.isSameActiveRepoSession(targetRepoId, capturedGen);

  let opSeq = 0;
  const nextOperationId = (prefix: string): string => {
    opSeq += 1;
    return `${prefix}-r3-test-${opSeq}`;
  };

  const syncStoresAfterSnapshotApplied = (nextSnap: RepoSnapshot): void => {
    const firstFile = nextSnap.files[0]?.repoPath ?? null;
    if (
      ui.selectedFilePath === null ||
      !nextSnap.files.some((f) => f.repoPath === ui.selectedFilePath)
    ) {
      ui.selectedFilePath = firstFile;
    }
  };

  const refsLoader = createRefsLoader({
    isSameActiveRepoSession,
    getRepoRefs: () => ui.repoRefs,
    setRepoRefs: (refs) => {
      ui.repoRefs = refs;
    },
    bumpHistoryRefreshSeq: () => {
      ui.historyRefreshSeq += 1;
    },
    repoOperationState,
  });

  const repoSnapshot = createRepoSnapshotController({
    activityController: activity.controller,
    repoOperationState,
    isSameActiveRepoSession,
    getRepoRefs: () => ui.repoRefs,
    acceptTransactionalRefs: (refs) => {
      if (options?.useRealRefsLoader) {
        refsLoader.acceptTransactionalRefs(refs);
      } else {
        ui.repoRefs = refs;
      }
    },
    syncStoresAfterSnapshotApplied,
    bumpHistoryRefreshSeq: () => {
      ui.historyRefreshSeq += 1;
    },
    getExternalOpenWindowRegistry: () => ui.externalOpenWindowRegistry,
    getWindowLabel: () => 'main',
    setNotice: (notice) => ui.setShellNotice(notice),
    getPendingManualRefresh: () => ui.pendingManualRefresh,
    setPendingManualRefresh: (next) => {
      ui.pendingManualRefresh = next;
    },
    loadRefsForActiveRepo: options?.useRealRefsLoader
      ? refsLoader.loadRefsForActiveRepo
      : async () => null,
    nextOperationId,
    invokeRefreshRepoSnapshot:
      options?.invokeRefreshRepoSnapshot ??
      (async (repoId) =>
        repoStore.snapshot && repoStore.snapshot.repoId === repoId
          ? repoStore.snapshot
          : makeSnapshot({ repoId })),
  });

  const workingCopyM12 = createWorkingCopyM12Operations({
    activityController: activity.controller,
    repoOperationState,
    invokeCancelBackendOperation: async () => {},
    isSameActiveRepoSession,
    rescanRepoSnapshot: repoSnapshot.rescanRepoSnapshot,
    rescanRepoSnapshotWithStatus: repoSnapshot.rescanRepoSnapshotWithStatus,
    syncStoresAfterSnapshotApplied,
    getActiveModalState: () => ({
      anyModalOpen: ui.isModalOpen(),
      hunkDiscardDialogOpen: ui.hunkDiscardDialogOpen,
      fileDiscardDialogOpen: ui.fileDiscardDialogOpen,
      otherModalOpen:
        ui.openQuicklyOpen ||
        ui.pendingCloneRequest !== null ||
        ui.branchCreateDialogOpen ||
        ui.branchOpDialog !== null,
    }),
  });

  const repoWrite = createRepoWriteOperations({
    activityController: activity.controller,
    repoOperationState,
    invokeCancelBackendOperation: async () => {},
    isSameActiveRepoSession,
    rescanRepoSnapshot: repoSnapshot.rescanRepoSnapshot,
    syncStoresAfterSnapshotApplied,
    nextOperationId,
    setNotice: (notice) => ui.setShellNotice(notice),
    refreshRepoAfterRecovery: (ctx) => workingCopyM12.refreshRepoForM12(ctx),
    isModalOpen: () => ui.isModalOpen(),
  });

  const repoPipeline: Partial<ShellRepoPipeline> = {
    isSameActiveRepoSession,
    loadRefsForActiveRepo: options?.useRealRefsLoader
      ? refsLoader.loadRefsForActiveRepo
      : async () => null,
    loadRefsForActiveRepoWithStatus: options?.useRealRefsLoader
      ? refsLoader.loadRefsForActiveRepoWithStatus
      : async () => ({ status: 'failed' as const, refs: null }),
    applyTransactionalRepoAndRefs: repoSnapshot.applyTransactionalRepoAndRefs,
    handleRefreshRepo: repoSnapshot.handleRefreshRepo,
    handleIncomingSnapshot: repoSnapshot.handleIncomingSnapshot,
    rescanRepoSnapshot: repoSnapshot.rescanRepoSnapshot,
    rescanRepoSnapshotWithStatus: repoSnapshot.rescanRepoSnapshotWithStatus,
    runRepoOperationExit: repoWrite.runRepoOperationExit,
    runStageOrUnstagePaths: repoWrite.runStageOrUnstagePaths,
    executeRepoCommit: repoWrite.executeRepoCommit,
    applyHunk: workingCopyM12.applyHunk,
    prepareDiscardFiles: workingCopyM12.prepareDiscardFiles,
    discardFiles: workingCopyM12.discardFiles,
    appendGitignore: workingCopyM12.appendGitignore,
    refreshRepoForM12: workingCopyM12.refreshRepoForM12,
    refreshActiveRepoForM12: workingCopyM12.refreshActiveRepoForM12,
  };

  const viewNavStub: Partial<ShellNavigation> = {
    handleSelectFile: (entry) => {
      ui.selectedFilePath = entry?.repoPath ?? null;
    },
    switchToWorkingCopyView: () => {
      ui.activeView = 'working_copy';
    },
    switchToBookmarksView: () => {
      ui.activeView = 'bookmarks';
    },
    switchToHistoryView: () => {
      ui.activeView = 'history';
    },
  };

  const branchOpsStub: Partial<ShellBranchOperations> = {
    openNewBranchDialog: () => {},
    openCheckoutBranchDialog: () => {},
    openCreateTrackingBranchDialog: () => {},
    openRenameBranchDialog: () => {},
    openDeleteBranchDialog: () => {},
    openMergeBranchDialog: () => {},
    openRebaseBranchDialog: () => {},
    executeCreateBranch: async () => null,
    handleBranchCreateDialogOpenChange: () => {},
  };

  const realSyncOps = options?.useRealSyncOperations
    ? createShellSyncOperations({
        ui,
        derived: shellDerived,
        repoOperationState,
        activityController: activity.controller,
        repoPipeline: repoPipeline as ShellRepoPipeline,
        switchToWorkingCopyView: () => {
          ui.activeView = 'working_copy';
        },
        sanitizeToolbarError: (err) => err,
        redactActivityText: (text) => text,
        invokeCancelBackendOperation: async () => {},
        createSyncChannel: options?.createSyncChannel,
      })
    : null;

  const syncOpsStub: Partial<ShellSyncOperations> = {
    runSyncFetch: async () => null,
    runSyncPull: async () => null,
    runSyncPush: async () => null,
    cancelActiveSyncOperation: async () => false,
    handleToolbarSyncFetch: async () => null,
    handleToolbarSyncPull: async () => null,
    handleToolbarSyncPush: async () => null,
    handlePullStrategyChange: () => {},
    handleDismissSyncError: () => {},
    handleRequestPullAfterNff: async () => {},
  };

  const effectiveSyncOps: ShellSyncOperations =
    realSyncOps ?? (syncOpsStub as ShellSyncOperations);

  const bookmarkCloneStub: Partial<ShellBookmarkCloneWorkflow> = {
    openOpenQuicklyPanel: () => {
      ui.openQuicklyOpen = true;
    },
    openCloneDialogFromAction: () => {},
    handleToolbarWindowFocusResult: () => {},
  };

  const slotBindings = createShellSlotBindings({
    ui,
    shellDerived,
    repoOperationState,
    appFocusStore,
    repoPipeline: repoPipeline as ShellRepoPipeline,
    viewNav: viewNavStub as ShellNavigation,
    branchOps: branchOpsStub as ShellBranchOperations,
    syncOps: effectiveSyncOps,
    bookmarkClone: bookmarkCloneStub as ShellBookmarkCloneWorkflow,
  });

  return {
    ui,
    appFocusStore,
    repoOperationState,
    activity,
    shellDerived,
    refsLoader,
    repoSnapshot,
    workingCopyM12,
    repoWrite,
    repoPipeline,
    syncOps: effectiveSyncOps,
    slotBindings,
  };
}

describe('12B.3 第 3 轮 7 项 P1 定点回归（R2-P1-01 .. R2-P1-07）', () => {
  it('R2-P1-01：保留旧 Hunk 按钮监听器在切文件（a→b）、跨仓及同仓 a→b→a 回切后调用均产生 0 次写请求，且仓库代次不覆盖文件选择代次', async () => {
    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    try {
      const ClientDiffViewer = await compileClientSvelteComponent<
        Record<string, unknown>
      >('src/components/diff-viewer/DiffViewer.svelte', host.renderer);

      const sentReqs: ApplyHunkRequest[] = [];
      const controller = createDiffViewerController({
        fetcher: async (req) =>
          makeTextDiff({
            repoId: req.repoId,
            repoPath: req.repoPath,
            basis: req.basis,
            stateVersion: req.stateVersion,
            indexVersion: req.indexVersion,
            requestId: req.requestId ?? 'req-r2-p1-01',
            sourceFingerprint: `sha256:fp-${req.repoId}-${req.repoPath}`,
          }),
      });
      await controller.setTarget({
        repoId: 'repo-A',
        repoPath: 'src/a.ts',
        displayPath: 'src/a.ts',
        stateVersion: 3,
        indexVersion: 2,
      });

      // 显式传入固定的主壳仓库选择代次（2），验证控制器自身文件选择代次绝不被覆盖
      const repoGenSig = fromStore(writable(2));
      const root = host.createHostRoot();
      const mounted = mount(ClientDiffViewer, {
        target: root,
        renderer: host.renderer,
        props: {
          controller,
          get selectionGeneration() {
            return repoGenSig.current;
          },
          onApplyHunk: async (req: ApplyHunkRequest) => {
            sentReqs.push(req);
            return makeSnapshot({ repoId: req.repoId, stateVersion: 10 });
          },
        },
      });
      flushSync();

      const oldBtnA = host.findByTestId(root, 'hunk-action-stage-0')!;
      expect(oldBtnA).not.toBeNull();
      const savedClickListenersA = [...(oldBtnA.listeners.get('click') ?? [])];
      expect(savedClickListenersA.length).toBeGreaterThan(0);

      const invokeSavedListeners = (
        btn: InMemoryElement,
        listeners: Array<(...args: unknown[]) => unknown>,
      ): void => {
        for (const fn of listeners) {
          fn({
            type: 'click',
            target: btn,
            currentTarget: btn,
            preventDefault() {},
            stopPropagation() {},
          });
        }
        flushSync();
      };

      // 1. 同仓切文件 a.ts -> b.ts 后调用旧 a.ts 按钮监听器：必须 0 次写请求（绝不拼出 b.ts 请求）
      await controller.setTarget({
        repoId: 'repo-A',
        repoPath: 'src/b.ts',
        displayPath: 'src/b.ts',
        stateVersion: 3,
        indexVersion: 2,
      });
      flushSync();
      invokeSavedListeners(oldBtnA, savedClickListenersA);
      await flushMicrotasks();
      expect(sentReqs).toHaveLength(0);

      // 2. 同仓 a.ts -> b.ts -> a.ts 回切（仓库代次仍为 2，但控制器文件代次已递增）：旧监听器仍产生 0 次写请求
      await controller.setTarget({
        repoId: 'repo-A',
        repoPath: 'src/a.ts',
        displayPath: 'src/a.ts',
        stateVersion: 3,
        indexVersion: 2,
      });
      flushSync();
      invokeSavedListeners(oldBtnA, savedClickListenersA);
      await flushMicrotasks();
      expect(sentReqs).toHaveLength(0);

      // 验证新挂载的 a.ts 按钮仍可正常执行 1 次合法写请求
      const freshBtnA = host.findByTestId(root, 'hunk-action-stage-0')!;
      expect(freshBtnA).not.toBe(oldBtnA);
      host.dispatchEvent(freshBtnA, 'click');
      await flushMicrotasks();
      expect(sentReqs).toHaveLength(1);
      expect(sentReqs[0].repoPath).toBe('src/a.ts');
      expect(sentReqs[0].sourceFingerprint).toBe('sha256:fp-repo-A-src/a.ts');

      // 3. 自定义 splitSlot 缓存旧回调，在同仓 a.ts -> b.ts -> a.ts（固定仓库代次 2）后调用旧 Split 回调：0 次写请求
      const splitSentReqs: ApplyHunkRequest[] = [];
      let capturedSplitCallbackA:
        | ((target: HunkHeaderTarget, action: HunkAction) => void)
        | undefined;
      const splitCtrl = createDiffViewerController({
        initialViewMode: 'split',
        fetcher: async (req) =>
          makeTextDiff({
            repoId: req.repoId,
            repoPath: req.repoPath,
            basis: req.basis,
            stateVersion: req.stateVersion,
            indexVersion: req.indexVersion,
            requestId: req.requestId ?? 'req-split',
            sourceFingerprint: `sha256:fp-${req.repoPath}`,
          }),
      });
      await splitCtrl.setTarget({
        repoId: 'repo-A',
        repoPath: 'src/a.ts',
        displayPath: 'src/a.ts',
        stateVersion: 3,
        indexVersion: 2,
      });
      const rootSplit = host.createHostRoot();
      const mountedSplit = mount(ClientDiffViewer, {
        target: rootSplit,
        renderer: host.renderer,
        props: {
          controller: splitCtrl,
          viewMode: 'split',
          selectionGeneration: 2,
          onApplyHunk: async (req: ApplyHunkRequest) => {
            splitSentReqs.push(req);
            return makeSnapshot({ repoId: req.repoId, stateVersion: 11 });
          },
          splitSlot: createClientSplitCaptureSnippet(host.renderer, (ctx) => {
            if (
              ctx.diff.repoPath === 'src/a.ts' &&
              capturedSplitCallbackA === undefined
            ) {
              capturedSplitCallbackA = ctx.onRequestHunkAction;
            }
          }),
        },
      });
      flushSync();
      expect(capturedSplitCallbackA).toBeTypeOf('function');

      await splitCtrl.setTarget({
        repoId: 'repo-A',
        repoPath: 'src/b.ts',
        displayPath: 'src/b.ts',
        stateVersion: 3,
        indexVersion: 2,
      });
      flushSync();
      await splitCtrl.setTarget({
        repoId: 'repo-A',
        repoPath: 'src/a.ts',
        displayPath: 'src/a.ts',
        stateVersion: 3,
        indexVersion: 2,
      });
      flushSync();

      capturedSplitCallbackA?.(
        {
          hunkId: 'hunk-0',
          hunkIndex: 0,
          title: '@@ -1,3 +1,4 @@',
          lineCount: 5,
          byteSize: 80,
          boundRepoId: 'repo-A',
          boundRepoPath: 'src/a.ts',
          boundBasis: 'Unstaged',
          boundSourceFingerprint: 'sha256:fp-src/a.ts',
        },
        'Stage',
      );
      await flushMicrotasks();
      expect(splitSentReqs).toHaveLength(0);

      // 4. 跨仓受控模式（repo-A -> repo-B）：调用旧 repo-A 按钮监听器产生 0 次写请求
      const crossRepoReqs: ApplyHunkRequest[] = [];
      const diffSig = fromStore(
        writable(
          makeTextDiff({
            repoId: 'repo-A',
            repoPath: 'src/a.ts',
            sourceFingerprint: 'sha256:fp-A',
          }),
        ),
      );
      const rootCross = host.createHostRoot();
      const mountedCross = mount(ClientDiffViewer, {
        target: rootCross,
        renderer: host.renderer,
        props: {
          get diff() {
            return diffSig.current;
          },
          onApplyHunk: async (req: ApplyHunkRequest) => {
            crossRepoReqs.push(req);
            return makeSnapshot({ repoId: req.repoId, stateVersion: 12 });
          },
        },
      });
      flushSync();

      const oldCrossBtnA = host.findByTestId(rootCross, 'hunk-action-stage-0')!;
      const savedCrossListeners = [
        ...(oldCrossBtnA.listeners.get('click') ?? []),
      ];
      expect(savedCrossListeners.length).toBeGreaterThan(0);

      diffSig.current = makeTextDiff({
        repoId: 'repo-B',
        repoPath: 'src/b.ts',
        sourceFingerprint: 'sha256:fp-B',
      });
      flushSync();

      invokeSavedListeners(oldCrossBtnA, savedCrossListeners);
      await flushMicrotasks();
      expect(crossRepoReqs).toHaveLength(0);

      unmount(mountedCross);
      unmount(mountedSplit);
      splitCtrl.dispose();
      unmount(mounted);
      controller.dispose();
    } finally {
      restoreGlobals();
    }
  });

  it('R2-P1-02：真实 createShellSlotBindings + FileList 卸载并切 B 再切 A（代次变化）后释放旧复制请求，主壳未收到旧反馈且无 derived_inert', async () => {
    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const warnMessages: string[] = [];
    const errorMessages: string[] = [];
    const warnSpy = vi.spyOn(console, 'warn').mockImplementation((...args) => {
      warnMessages.push(args.map(String).join(' '));
    });
    const errorSpy = vi.spyOn(console, 'error').mockImplementation((...args) => {
      errorMessages.push(args.map(String).join(' '));
    });

    try {
      const ClientFileList = await compileClientSvelteComponent<
        Record<string, unknown>
      >('src/components/working-copy/FileList.svelte', host.renderer);

      const harness = createProductionShellTestHarness();
      const entryA = makeFileEntry({ repoPath: 'src/a.ts' });
      const entryB = makeFileEntry({ repoPath: 'src/b.ts' });

      const genA1 = repoStore.selectRepo('repo-A');
      repoStore.applySnapshot(
        makeSnapshot({
          repoId: 'repo-A',
          stateVersion: 2,
          indexVersion: 1,
          files: [entryA],
        }),
        { generation: genA1 },
      );

      const clipboardDeferred = createDeferred<void>();
      const root = host.createHostRoot();
      const mounted = mount(ClientFileList, {
        target: root,
        renderer: host.renderer,
        props: {
          get repoId() {
            return harness.slotBindings.fileListProps.repoId;
          },
          get selectionGeneration() {
            return harness.slotBindings.fileListProps.selectionGeneration;
          },
          get files() {
            return harness.slotBindings.fileListProps.files;
          },
          get allowedActions() {
            return harness.slotBindings.fileListProps.allowedActions;
          },
          get worktreePath() {
            return harness.slotBindings.fileListProps.worktreePath;
          },
          get stateVersion() {
            return harness.slotBindings.fileListProps.stateVersion;
          },
          get indexVersion() {
            return harness.slotBindings.fileListProps.indexVersion;
          },
          onFileMenuFeedback: harness.slotBindings.fileListProps.onFileMenuFeedback,
          writeClipboardText: async () => {
            await clipboardDeferred.promise;
          },
        },
      });
      flushSync();

      // 1. A 仓打开右键菜单并触发异步复制相对路径
      const rowA = host.findByTestId(root, 'file-list-file-row')!;
      host.dispatchEvent(rowA, 'contextmenu', { clientX: 20, clientY: 30 });
      const copyItem = host.findByTestId(
        root,
        'file-menu-action-copy_relative_path',
      )!;
      host.dispatchEvent(copyItem, 'click');
      flushSync();

      // 2. 卸载 FileList
      unmount(mounted);
      flushSync();

      // 3. 切到 B 仓再切回 A 仓（仓库代次从 genA1 递增到 genA2）
      const genB = repoStore.selectRepo('repo-B');
      repoStore.applySnapshot(
        makeSnapshot({
          repoId: 'repo-B',
          stateVersion: 1,
          indexVersion: 1,
          files: [entryB],
        }),
        { generation: genB },
      );
      const genA2 = repoStore.selectRepo('repo-A');
      expect(genA2).toBeGreaterThan(genA1);
      repoStore.applySnapshot(
        makeSnapshot({
          repoId: 'repo-A',
          stateVersion: 3,
          indexVersion: 1,
          files: [entryA],
        }),
        { generation: genA2 },
      );

      // 4. 释放旧复制请求
      clipboardDeferred.resolve();
      await flushMicrotasks();
      flushSync();

      // 主壳绝不能收到旧会话反馈，且不能出现 derived_inert
      expect(harness.ui.activeShellNotice).toBeNull();
      expect(harness.ui.activeShellNoticeMeta).toBeNull();
      expect(warnMessages.join('\n')).not.toContain('derived_inert');
      expect(errorMessages.join('\n')).not.toContain('derived_inert');

      // 5. 二次防线：即使外部直接向主壳回传带旧 selectionGeneration 的 FileMenuFeedback，主壳也必须按代次过滤丢弃
      harness.slotBindings.fileListProps.onFileMenuFeedback({
        level: 'success',
        title: '已复制相对路径',
        message: '已复制相对路径 a.ts',
        repoId: 'repo-A',
        selectionGeneration: genA1,
      });
      expect(harness.ui.activeShellNotice).toBeNull();
      expect(harness.ui.activeShellNoticeMeta).toBeNull();
    } finally {
      warnSpy.mockRestore();
      errorSpy.mockRestore();
      restoreGlobals();
    }
  });

  it('R2-P1-03：(a) 受控无刷新处理器收到 InvalidInput+新版本立即作废旧身份禁止二次提交且不报成功；(b) 异步加载延迟时 loading=true 期间不提前报成功，失败时不保留成功提示，接纳新 Diff 或选区消失后才报成功', async () => {
    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    try {
      const ClientDiffViewer = await compileClientSvelteComponent<
        Record<string, unknown>
      >('src/components/diff-viewer/DiffViewer.svelte', host.renderer);

      // (a) 受控 Diff，无刷新处理器：收到 InvalidInput + 新版本后旧身份立即作废、第二次提交被阻断、绝不宣布已刷新
      const controlledSent: ApplyHunkRequest[] = [];
      const rootControlled = host.createHostRoot();
      const mountedControlled = mount(ClientDiffViewer, {
        target: rootControlled,
        renderer: host.renderer,
        props: {
          diff: makeTextDiff({
            repoId: 'repo-12b3',
            repoPath: 'src/last.ts',
            stateVersion: 3,
            indexVersion: 2,
            sourceFingerprint: 'sha256:fp-old-v3',
          }),
          onApplyHunk: async (req: ApplyHunkRequest) => {
            controlledSent.push(req);
            throw {
              code: 'InvalidInput',
              message: 'No unstaged or conflicted files are available to stage',
              retryable: false,
              details: null,
              latestStateVersion: 4,
              latestIndexVersion: 2,
            } satisfies CommandError;
          },
        },
      });
      flushSync();

      const btnControlled = host.findByTestId(
        rootControlled,
        'hunk-action-stage-0',
      )!;
      host.dispatchEvent(btnControlled, 'click');
      await flushMicrotasks();
      flushSync();

      expect(controlledSent).toHaveLength(1);
      const fbControlled = host.findByTestId(
        rootControlled,
        'diff-hunk-feedback',
      )!;
      expect(fbControlled.getAttribute('data-needs-recovery')).toBe('true');
      expect(readNodeText(fbControlled)).not.toContain('已刷新最新差异');
      expect(readNodeText(fbControlled)).toContain('自动补偿刷新失败');
      expect(
        host
          .findByTestId(rootControlled, 'hunk-action-stage-0')
          ?.getAttribute('aria-disabled'),
      ).toBe('true');

      // 再次点击旧身份按钮：必须被彻底阻断（仍是 1 次请求）
      host.dispatchEvent(
        host.findByTestId(rootControlled, 'hunk-action-stage-0')!,
        'click',
      );
      await flushMicrotasks();
      expect(controlledSent).toHaveLength(1);
      unmount(mountedControlled);

      // (b-1) 控制器 + target prop 异步加载新版本延迟：loading=true 时绝不提前宣布刷新成功，加载失败绝不保留成功提示
      const v4FailDeferred = createDeferred<DiffResponse>();
      const ctrlFail = createDiffViewerController({
        fetcher: async (req) => {
          if (req.stateVersion === 3) {
            return makeTextDiff({
              repoId: req.repoId,
              repoPath: req.repoPath,
              basis: req.basis,
              stateVersion: 3,
              indexVersion: 2,
              requestId: req.requestId ?? 'req-v3',
              sourceFingerprint: 'sha256:fp-v3',
            });
          }
          return await v4FailDeferred.promise;
        },
      });
      const targetFailSig = fromStore(
        writable<DiffSelectionTarget | null>({
          repoId: 'repo-12b3',
          repoPath: 'src/last.ts',
          displayPath: 'src/last.ts',
          stateVersion: 3,
          indexVersion: 2,
        }),
      );
      const rootDelayFail = host.createHostRoot();
      const mountedDelayFail = mount(ClientDiffViewer, {
        target: rootDelayFail,
        renderer: host.renderer,
        props: {
          controller: ctrlFail,
          get target() {
            return targetFailSig.current;
          },
          onApplyHunk: async () => {
            throw {
              code: 'InvalidInput',
              message: 'No unstaged or conflicted files are available to stage',
              retryable: false,
              details: null,
              latestStateVersion: 4,
              latestIndexVersion: 2,
            } satisfies CommandError;
          },
          // 模拟生产链路：仅推进目标版本，由 diffViewerPropSync 异步启动新 Diff 加载（不手工 await setTarget）
          onRefreshAfterHunk: async () => {
            targetFailSig.current = {
              repoId: 'repo-12b3',
              repoPath: 'src/last.ts',
              displayPath: 'src/last.ts',
              stateVersion: 4,
              indexVersion: 2,
            };
            return { ok: true };
          },
        },
      });
      await flushMicrotasks();
      flushSync();
      expect(ctrlFail.getState().activeDiff?.stateVersion).toBe(3);

      host.dispatchEvent(
        host.findByTestId(rootDelayFail, 'hunk-action-stage-0')!,
        'click',
      );
      await flushMicrotasks();
      flushSync();

      // 此时新版本 v4 仍在 loading=true，绝不能提前宣布“已刷新最新差异”
      expect(ctrlFail.getState().loading).toBe(true);
      const fbDuringLoading = host.findByTestId(
        rootDelayFail,
        'diff-hunk-feedback',
      )!;
      expect(readNodeText(fbDuringLoading)).not.toContain('已刷新最新差异');

      // 新 Diff 加载失败：必须转为刷新失败，绝不保留成功提示
      v4FailDeferred.reject({
        code: 'IoError',
        message: '读取最新差异超时',
        retryable: true,
        details: null,
      } satisfies CommandError);
      await flushMicrotasks();
      flushSync();

      const fbAfterLoadFail = host.findByTestId(
        rootDelayFail,
        'diff-hunk-feedback',
      )!;
      expect(fbAfterLoadFail.getAttribute('data-feedback-level')).toBe('error');
      expect(fbAfterLoadFail.getAttribute('data-needs-recovery')).toBe('true');
      expect(readNodeText(fbAfterLoadFail)).toContain('自动补偿刷新失败');
      expect(readNodeText(fbAfterLoadFail)).toContain('读取最新差异超时');
      expect(readNodeText(fbAfterLoadFail)).not.toContain('已刷新最新差异');
      unmount(mountedDelayFail);
      ctrlFail.dispose();

      // (b-2) 新版本延迟加载最终成功并被控制器接纳：接纳前不报成功，接纳后立即报刷新成功
      const v4OkDeferred = createDeferred<DiffResponse>();
      let v4RequestId = '';
      const ctrlOk = createDiffViewerController({
        fetcher: async (req) => {
          if (req.stateVersion === 3) {
            return makeTextDiff({
              repoId: req.repoId,
              repoPath: req.repoPath,
              basis: req.basis,
              stateVersion: 3,
              indexVersion: 2,
              requestId: req.requestId ?? 'req-ok-v3',
              sourceFingerprint: 'sha256:fp-ok-v3',
            });
          }
          v4RequestId = req.requestId ?? 'req-ok-v4';
          return await v4OkDeferred.promise;
        },
      });
      const targetOkSig = fromStore(
        writable<DiffSelectionTarget | null>({
          repoId: 'repo-12b3',
          repoPath: 'src/last.ts',
          displayPath: 'src/last.ts',
          stateVersion: 3,
          indexVersion: 2,
        }),
      );
      const rootDelayOk = host.createHostRoot();
      const mountedDelayOk = mount(ClientDiffViewer, {
        target: rootDelayOk,
        renderer: host.renderer,
        props: {
          controller: ctrlOk,
          get target() {
            return targetOkSig.current;
          },
          onApplyHunk: async () => {
            throw {
              code: 'InvalidInput',
              message: 'No unstaged or conflicted files are available to stage',
              retryable: false,
              details: null,
              latestStateVersion: 4,
              latestIndexVersion: 2,
            } satisfies CommandError;
          },
          onRefreshAfterHunk: async () => {
            targetOkSig.current = {
              repoId: 'repo-12b3',
              repoPath: 'src/last.ts',
              displayPath: 'src/last.ts',
              stateVersion: 4,
              indexVersion: 2,
            };
            return { ok: true };
          },
        },
      });
      await flushMicrotasks();
      flushSync();

      host.dispatchEvent(
        host.findByTestId(rootDelayOk, 'hunk-action-stage-0')!,
        'click',
      );
      await flushMicrotasks();
      flushSync();

      expect(ctrlOk.getState().loading).toBe(true);
      expect(
        readNodeText(host.findByTestId(rootDelayOk, 'diff-hunk-feedback')!),
      ).not.toContain('已刷新最新差异');

      v4OkDeferred.resolve(
        makeTextDiff({
          repoId: 'repo-12b3',
          repoPath: 'src/last.ts',
          basis: 'Unstaged',
          stateVersion: 4,
          indexVersion: 2,
          requestId: v4RequestId,
          sourceFingerprint: 'sha256:fp-ok-v4',
        }),
      );
      await flushMicrotasks();
      flushSync();

      expect(ctrlOk.getState().loading).toBe(false);
      expect(ctrlOk.getState().activeDiff?.sourceFingerprint).toBe(
        'sha256:fp-ok-v4',
      );
      expect(
        readNodeText(host.findByTestId(rootDelayOk, 'diff-hunk-feedback')!),
      ).toContain('已刷新最新差异');
      unmount(mountedDelayOk);
      ctrlOk.dispose();

      // (b-3) 目标选区明确消失（target 变为 null）：确认终态后正常宣布刷新成功
      const ctrlClear = createDiffViewerController({
        fetcher: async (req) =>
          makeTextDiff({
            repoId: req.repoId,
            repoPath: req.repoPath,
            basis: req.basis,
            stateVersion: req.stateVersion,
            indexVersion: req.indexVersion,
            requestId: req.requestId ?? 'req-clear',
            sourceFingerprint: 'sha256:fp-clear-v3',
          }),
      });
      const targetClearSig = fromStore(
        writable<DiffSelectionTarget | null>({
          repoId: 'repo-12b3',
          repoPath: 'src/last.ts',
          displayPath: 'src/last.ts',
          stateVersion: 3,
          indexVersion: 2,
        }),
      );
      const rootClear = host.createHostRoot();
      const mountedClear = mount(ClientDiffViewer, {
        target: rootClear,
        renderer: host.renderer,
        props: {
          controller: ctrlClear,
          get target() {
            return targetClearSig.current;
          },
          onApplyHunk: async () => {
            throw {
              code: 'InvalidInput',
              message: 'No unstaged or conflicted files are available to stage',
              retryable: false,
              details: null,
              latestStateVersion: 4,
              latestIndexVersion: 2,
            } satisfies CommandError;
          },
          onRefreshAfterHunk: async () => {
            targetClearSig.current = null;
            return { ok: true };
          },
        },
      });
      await flushMicrotasks();
      flushSync();

      host.dispatchEvent(
        host.findByTestId(rootClear, 'hunk-action-stage-0')!,
        'click',
      );
      await flushMicrotasks();
      flushSync();

      expect(ctrlClear.getState().target).toBeNull();
      expect(ctrlClear.getState().activeDiff).toBeNull();
      const fbClear = host.findByTestId(rootClear, 'diff-hunk-feedback')!;
      expect(fbClear.getAttribute('data-needs-recovery')).toBe('false');
      expect(readNodeText(fbClear)).toContain('目标选区已清空');
      unmount(mountedClear);
      ctrlClear.dispose();
    } finally {
      restoreGlobals();
    }
  });

  it('R2-P1-04：右键 Stage 与 Unstage 收到 { needsRecovery: true, writeSucceeded: true, rescanError } 时触发补偿刷新、建立恢复锁、阻断重复提交并统一 Activity 终态', async () => {
    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    try {
      const ClientFileList = await compileClientSvelteComponent<
        Record<string, unknown>
      >('src/components/working-copy/FileList.svelte', host.renderer);

      let stageInvokeCount = 0;
      let unstageInvokeCount = 0;
      let refreshInvokeCount = 0;
      const refreshGate = createDeferred<RepoSnapshot>();

      const harness = createProductionShellTestHarness({
        invokeRefreshRepoSnapshot: async () => {
          refreshInvokeCount += 1;
          return await refreshGate.promise;
        },
      });

      const partialEntry = makeFileEntry({
        repoPath: 'src/stage-recovery.ts',
        indexStatus: 'Modified',
        worktreeStatus: 'Modified',
      });
      const snapV4 = makeSnapshot({
        repoId: 'repo-r2-p1-04',
        stateVersion: 4,
        indexVersion: 3,
        files: [partialEntry],
      });
      const gen = repoStore.selectRepo('repo-r2-p1-04');
      repoStore.applySnapshot(snapV4, { generation: gen });

      setIpcTransportAdapter({
        async invoke<T>(command: string): Promise<T> {
          if (command === IPC_COMMANDS.REPO_STAGE_PATHS) {
            stageInvokeCount += 1;
            throw {
              code: 'IoError',
              message:
                "Write operation 'stage-1' succeeded, but post-write rescan failed and recovery is required: re-scan IO",
              retryable: true,
              details: {
                needsRecovery: true,
                writeSucceeded: true,
                rescanError: 're-scan IO',
              },
              latestStateVersion: 4,
              latestIndexVersion: 3,
            } satisfies CommandError;
          }
          if (command === IPC_COMMANDS.REPO_UNSTAGE_PATHS) {
            unstageInvokeCount += 1;
            throw {
              code: 'IoError',
              message:
                "Write operation 'unstage-1' succeeded, but post-write rescan failed and recovery is required: index rescan IO",
              retryable: true,
              details: {
                needsRecovery: true,
                writeSucceeded: true,
                rescanError: 'index rescan IO',
              },
              latestStateVersion: 4,
              latestIndexVersion: 3,
            } satisfies CommandError;
          }
          throw new Error(`unexpected command: ${command}`);
        },
      });

      const root = host.createHostRoot();
      const mounted = mount(ClientFileList, {
        target: root,
        renderer: host.renderer,
        props: {
          get repoId() {
            return harness.slotBindings.fileListProps.repoId;
          },
          get selectionGeneration() {
            return harness.slotBindings.fileListProps.selectionGeneration;
          },
          get files() {
            return harness.slotBindings.fileListProps.files;
          },
          get allowedActions() {
            return harness.slotBindings.fileListProps.allowedActions;
          },
          get isBusy() {
            return harness.slotBindings.fileListProps.isBusy;
          },
          get needsRecovery() {
            return harness.slotBindings.fileListProps.needsRecovery;
          },
          get recoveryReason() {
            return harness.slotBindings.fileListProps.recoveryReason;
          },
          get refreshSuccessGeneration() {
            return harness.slotBindings.fileListProps.refreshSuccessGeneration;
          },
          get worktreePath() {
            return harness.slotBindings.fileListProps.worktreePath;
          },
          get stateVersion() {
            return harness.slotBindings.fileListProps.stateVersion;
          },
          get indexVersion() {
            return harness.slotBindings.fileListProps.indexVersion;
          },
          onStagePaths: harness.slotBindings.fileListProps.onStagePaths,
          onUnstagePaths: harness.slotBindings.fileListProps.onUnstagePaths,
          onStageAll: harness.slotBindings.fileListProps.onStageAll,
          onUnstageAll: harness.slotBindings.fileListProps.onUnstageAll,
          onRequestRefresh: harness.slotBindings.fileListProps.onRequestRefresh,
          onFileMenuFeedback: harness.slotBindings.fileListProps.onFileMenuFeedback,
          onRecoveryBlockChange:
            harness.slotBindings.fileListProps.onRecoveryBlockChange,
        },
      });
      flushSync();

      // 1. 右键 Stage 触发写后重扫失败
      const row = host.findByTestId(root, 'file-list-file-row')!;
      host.dispatchEvent(row, 'contextmenu', { clientX: 24, clientY: 36 });
      host.dispatchEvent(
        host.findByTestId(root, 'file-menu-action-stage')!,
        'click',
      );
      await flushMicrotasks();
      flushSync();

      expect(stageInvokeCount).toBe(1);
      expect(refreshInvokeCount).toBe(1);
      expect(harness.repoOperationState.isRepoNeedsRecovery('repo-r2-p1-04')).toBe(
        true,
      );

      // Activity 终态明确标识写成功但重扫失败（需恢复），不记为成功也不误报普通未写入失败
      expect(harness.activity.completed).toHaveLength(0);
      expect(harness.activity.failed).toHaveLength(1);
      const actErr = harness.activity.failed[0].error as CommandError;
      expect(actErr.message).toContain('暂存已完成，但写后重扫刷新仓库状态失败');
      expect(Reflect.get(actErr.details ?? {}, 'needsRecovery')).toBe(true);
      expect(Reflect.get(actErr.details ?? {}, 'writeSucceeded')).toBe(true);

      // 文件菜单反馈准确区分写成功但刷新失败
      const menuFb = host.findByTestId(root, 'file-menu-feedback')!;
      expect(readNodeText(menuFb)).toContain('暂存已完成，但仓库状态刷新失败');

      // 2. 补偿刷新尚未接纳前，再次打开右键菜单：Stage / Unstage 均已禁用，点击产生 0 次重复提交
      host.dispatchEvent(row, 'contextmenu', { clientX: 24, clientY: 36 });
      const stageAgainItem = host.findByTestId(root, 'file-menu-action-stage')!;
      const unstageBlockedItem = host.findByTestId(
        root,
        'file-menu-action-unstage',
      )!;
      expect(stageAgainItem.getAttribute('aria-disabled')).toBe('true');
      expect(unstageBlockedItem.getAttribute('aria-disabled')).toBe('true');
      host.dispatchEvent(stageAgainItem, 'click');
      await flushMicrotasks();
      expect(stageInvokeCount).toBe(1);

      // 3. 放行补偿刷新（同版本 v4 成功接纳）解除恢复锁，再测右键 Unstage 同样走结构化写后恢复
      refreshGate.resolve(snapV4);
      await flushMicrotasks();
      flushSync();
      expect(harness.repoOperationState.isRepoNeedsRecovery('repo-r2-p1-04')).toBe(
        false,
      );

      host.dispatchEvent(row, 'contextmenu', { clientX: 24, clientY: 36 });
      const unstageItem = host.findByTestId(root, 'file-menu-action-unstage')!;
      expect(unstageItem.getAttribute('aria-disabled')).toBeNull();
      host.dispatchEvent(unstageItem, 'click');
      await flushMicrotasks();
      flushSync();

      expect(unstageInvokeCount).toBe(1);
      expect(refreshInvokeCount).toBe(2);
      const unstageActErr = harness.activity.failed[1].error as CommandError;
      expect(unstageActErr.message).toContain(
        '取消暂存已完成，但写后重扫刷新仓库状态失败',
      );
      expect(Reflect.get(unstageActErr.details ?? {}, 'needsRecovery')).toBe(true);
      expect(Reflect.get(unstageActErr.details ?? {}, 'writeSucceeded')).toBe(
        true,
      );

      unmount(mounted);
    } finally {
      restoreGlobals();
    }
  });

  it('R2-P1-05：版本推进不再误判为明确拒写，精准分类 SWAP_VERIFY_IO_ERROR、ROLLBACK_FAILED、ConfirmedNotMoved 与 GitCliFailed', () => {
    const expected = { expectedStateVersion: 3, expectedIndexVersion: 2 };

    // 1. macOS 更新 .gitignore 原子交换后 SWAP_VERIFY_IO_ERROR（带版本推进）：需人工核对 + 保留恢复路径 + 进入恢复保护，绝不报已拒绝写入
    const swapVerifyErr: CommandError = {
      code: 'IoError',
      message:
        "更新仓库根 .gitignore 发生并发冲突或部分替换异常，已保留文件与恢复路径供人工核对: SWAP_VERIFY_IO_ERROR: 原子交换已完成但读取校验发生 I/O 错误（EIO），未删除任何文件；原文件副本保留在 '/repo/.gitignore.tmp-1'，当前目标位于 '/repo/.gitignore'，请核对后手动处理",
      retryable: false,
      details: null,
      latestStateVersion: 5,
      latestIndexVersion: 2,
    };
    const swapVerifyFb = formatIgnoreCommandErrorFeedback(
      swapVerifyErr,
      'build.log',
      expected,
    );
    expect(swapVerifyFb.outcomeKind).toBe('uncertain_needs_recovery');
    expect(swapVerifyFb.needsRecovery).toBe(true);
    expect(swapVerifyFb.needsRefresh).toBe(true);
    expect(swapVerifyFb.title).not.toContain('已拒绝写入');
    expect(swapVerifyFb.title).not.toContain('已过期');
    expect(swapVerifyFb.message).toContain('/repo/.gitignore.tmp-1');
    expect(swapVerifyFb.message).toContain('/repo/.gitignore');
    expect(swapVerifyFb.nextStep).toContain('人工核对');

    // 2. macOS 更新 .gitignore 反向换回失败 ROLLBACK_FAILED（带版本推进）：同上
    const rollbackErr: CommandError = {
      code: 'IoError',
      message:
        "更新仓库根 .gitignore 发生并发冲突或部分替换异常，已保留文件与恢复路径供人工核对: ROLLBACK_FAILED: 检测到并发修改但反向原子换回失败（EACCES），未删除任何文件；原文件副本仍保留在 '/repo/.gitignore.bak-2'，当前目标位于 '/repo/.gitignore'，请手动恢复",
      retryable: false,
      details: null,
      latestStateVersion: 5,
      latestIndexVersion: 2,
    };
    const rollbackFb = formatIgnoreCommandErrorFeedback(
      rollbackErr,
      'build.log',
      expected,
    );
    expect(rollbackFb.outcomeKind).toBe('uncertain_needs_recovery');
    expect(rollbackFb.needsRecovery).toBe(true);
    expect(rollbackFb.needsRefresh).toBe(true);
    expect(rollbackFb.title).not.toContain('已拒绝写入');
    expect(rollbackFb.message).toContain('/repo/.gitignore.bak-2');
    expect(rollbackFb.message).toContain('/repo/.gitignore');

    // 3. 单文件移入废纸篓 ConfirmedNotMoved（带版本推进）：保持废纸篓失败真实归类，绝不误报为版本/凭据过期，同时标记 needsRefresh 同步视图
    const trashNotMovedErr: CommandError = {
      code: 'IoError',
      message:
        "将未跟踪路径 'notes/tmp.txt' 移入废纸篓失败（已确认原文件未被移动且未永久删除）: trash permission denied",
      retryable: true,
      details: { disposition: 'ConfirmedNotMoved' },
      latestStateVersion: 5,
      latestIndexVersion: 2,
    };
    expect(isDiscardStaleOrExpiredError(trashNotMovedErr, expected)).toBe(false);
    const trashFb = formatDiscardCommandErrorFeedback(
      'execute',
      trashNotMovedErr,
      expected,
    );
    expect(trashFb.outcomeKind).toBe('error');
    expect(trashFb.needsRecovery).toBe(false);
    expect(trashFb.needsRefresh).toBe(true);
    expect(trashFb.title).toContain('移入系统废纸篓失败');
    expect(trashFb.title).not.toContain('已过期');
    expect(trashFb.title).not.toContain('凭据');

    // 4. Hunk 普通 GitCliFailed（补丁应用失败 + 版本推进）：保持补丁应用失败归类，绝不误报为版本/凭据过期，但仍触发刷新
    const gitCliErr: CommandError = {
      code: 'GitCliFailed',
      message: 'error: patch failed: src/demo.ts:10',
      retryable: false,
      details: null,
      latestStateVersion: 5,
      latestIndexVersion: 3,
    };
    const gitCliNature = classifyHunkErrorNature(gitCliErr, expected);
    expect(gitCliNature.hasVersionAdvancement).toBe(true);
    expect(gitCliNature.isApplyFailure).toBe(true);
    expect(gitCliNature.isStale).toBe(false);
    expect(gitCliNature.shouldInvalidateAndRefresh).toBe(true);

    const gitCliFb = classifyHunkApplyError(
      gitCliErr,
      'Stage',
      'src/demo.ts',
      expected,
    );
    expect(gitCliFb.title).toContain('补丁应用失败');
    expect(gitCliFb.title).not.toContain('版本已过期');
    expect(gitCliFb.title).not.toContain('凭据');
  });

  it('R2-P1-06：自动补偿刷新失败建立 v4 恢复锁（按钮禁用）-> 手动刷新成功仍返回同版本 v4 -> DiffViewer 与 FileList 按钮立即恢复可用', async () => {
    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    try {
      const ClientDiffViewer = await compileClientSvelteComponent<
        Record<string, unknown>
      >('src/components/diff-viewer/DiffViewer.svelte', host.renderer);
      const ClientFileList = await compileClientSvelteComponent<
        Record<string, unknown>
      >('src/components/working-copy/FileList.svelte', host.renderer);

      const entryV4 = makeFileEntry({
        repoPath: 'src/same-ver.ts',
        indexStatus: 'Unmodified',
        worktreeStatus: 'Modified',
      });
      const snapV4 = makeSnapshot({
        repoId: 'repo-r2-p1-06',
        stateVersion: 4,
        indexVersion: 3,
        files: [entryV4],
      });

      let failAutoRefresh = true;
      const harness = createProductionShellTestHarness({
        invokeRefreshRepoSnapshot: async () => {
          if (failAutoRefresh) {
            throw {
              code: 'IoError',
              message: '首次补偿刷新网络抖动',
              retryable: true,
              details: null,
            } satisfies CommandError;
          }
          // 手动刷新合法返回同一版本号 v4（仓库无新增变更）
          return snapV4;
        },
      });

      const gen = repoStore.selectRepo('repo-r2-p1-06');
      repoStore.applySnapshot(snapV4, { generation: gen });
      harness.ui.selectedFilePath = 'src/same-ver.ts';

      const rootDiff = host.createHostRoot();
      const mountedDiff = mount(ClientDiffViewer, {
        target: rootDiff,
        renderer: host.renderer,
        props: {
          diff: makeTextDiff({
            repoId: 'repo-r2-p1-06',
            repoPath: 'src/same-ver.ts',
            stateVersion: 4,
            indexVersion: 3,
            sourceFingerprint: 'sha256:fp-same-v4',
          }),
          get selectionGeneration() {
            return harness.slotBindings.diffViewerProps.selectionGeneration;
          },
          get hunkRecoveryBlocked() {
            return harness.slotBindings.diffViewerProps.hunkRecoveryBlocked;
          },
          get hunkRecoveryReason() {
            return harness.slotBindings.diffViewerProps.hunkRecoveryReason;
          },
          get refreshSuccessGeneration() {
            return harness.slotBindings.diffViewerProps.refreshSuccessGeneration;
          },
          get refreshAttemptGeneration() {
            return harness.slotBindings.diffViewerProps.refreshAttemptGeneration;
          },
          onApplyHunk: async () => {
            throw {
              code: 'IoError',
              message: 'post-write rescan failed',
              retryable: true,
              details: {
                needsRecovery: true,
                writeSucceeded: true,
                rescanError: 'rescan timeout',
              },
            } satisfies CommandError;
          },
          onRefreshAfterHunk:
            harness.slotBindings.diffViewerProps.onRefreshAfterHunk,
          onRecoveryBlockChange:
            harness.slotBindings.diffViewerProps.onRecoveryBlockChange,
        },
      });

      const rootFiles = host.createHostRoot();
      const mountedFiles = mount(ClientFileList, {
        target: rootFiles,
        renderer: host.renderer,
        props: {
          get repoId() {
            return harness.slotBindings.fileListProps.repoId;
          },
          get selectionGeneration() {
            return harness.slotBindings.fileListProps.selectionGeneration;
          },
          get files() {
            return harness.slotBindings.fileListProps.files;
          },
          get allowedActions() {
            return harness.slotBindings.fileListProps.allowedActions;
          },
          get needsRecovery() {
            return harness.slotBindings.fileListProps.needsRecovery;
          },
          get recoveryReason() {
            return harness.slotBindings.fileListProps.recoveryReason;
          },
          get refreshSuccessGeneration() {
            return harness.slotBindings.fileListProps.refreshSuccessGeneration;
          },
          get stateVersion() {
            return harness.slotBindings.fileListProps.stateVersion;
          },
          get indexVersion() {
            return harness.slotBindings.fileListProps.indexVersion;
          },
          onStagePaths: async () => {
            throw {
              code: 'IoError',
              message: 'stage rescan failed',
              retryable: true,
              details: {
                needsRecovery: true,
                writeSucceeded: true,
                rescanError: 'rescan timeout',
              },
            } satisfies CommandError;
          },
          onStageAll: async () => {},
          onRequestRefresh: harness.slotBindings.fileListProps.onRequestRefresh,
          onRecoveryBlockChange:
            harness.slotBindings.fileListProps.onRecoveryBlockChange,
        },
      });
      flushSync();

      // 1. 触发 DiffViewer 自动补偿刷新失败 -> 建立 v4 本地与主壳恢复锁
      host.dispatchEvent(
        host.findByTestId(rootDiff, 'hunk-action-stage-0')!,
        'click',
      );
      await flushMicrotasks();
      flushSync();

      // 此时 Stage 按钮在 DiffViewer 与 FileList 均禁用
      expect(
        host
          .findByTestId(rootDiff, 'hunk-action-stage-0')
          ?.getAttribute('aria-disabled'),
      ).toBe('true');
      expect(harness.repoOperationState.isRepoNeedsRecovery('repo-r2-p1-06')).toBe(
        true,
      );
      const stageAllBtn = host.findByTestId(rootFiles, 'file-list-stage-all')!;
      expect(stageAllBtn.getAttribute('disabled')).not.toBeNull();

      // 2. 用户执行手动刷新，后端合法返回同一版本号 v4（未推进到 v5）
      failAutoRefresh = false;
      const refreshed = await harness.repoSnapshot.handleRefreshRepo(
        'repo-r2-p1-06',
      );
      expect(refreshed?.stateVersion).toBe(4);
      harness.repoSnapshot.handleIncomingSnapshot(refreshed!);
      await flushMicrotasks();
      flushSync();

      // 3. 断言同版本 v4 刷新后立即解除主壳与双组件恢复锁，按钮恢复可用
      expect(repoStore.stateVersion).toBe(4);
      expect(harness.repoOperationState.isRepoNeedsRecovery('repo-r2-p1-06')).toBe(
        false,
      );
      expect(
        host
          .findByTestId(rootDiff, 'hunk-action-stage-0')
          ?.getAttribute('aria-disabled'),
      ).toBeNull();
      expect(
        host
          .findByTestId(rootFiles, 'file-list-stage-all')
          ?.getAttribute('disabled'),
      ).toBeNull();

      unmount(mountedFiles);
      unmount(mountedDiff);
    } finally {
      restoreGlobals();
    }
  });

  it('R2-P1-07：Hunk 确认框打开（isModalOpen=true）与前端恢复锁生效时，原生菜单同步禁用 working_copy.stage_all 等写项、保留 Refresh 可用，且快捷键/注册动作/最终写入口全部拒绝背景写入', async () => {
    const ipcLog: Array<{ command: string; args?: Record<string, unknown> }> = [];
    const entry = makeFileEntry({
      repoPath: 'src/guard.ts',
      indexStatus: 'Modified',
      worktreeStatus: 'Modified',
    });
    const snap = makeSnapshot({
      repoId: 'repo-r2-p1-07',
      stateVersion: 4,
      indexVersion: 3,
      files: [entry],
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

    setIpcTransportAdapter({
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        ipcLog.push({ command, args });
        if (command === IPC_COMMANDS.REPO_APPLY_HUNK) {
          return makeSnapshot({
            ...snap,
            stateVersion: 5,
            indexVersion: 4,
          }) as T;
        }
        return snap as T;
      },
    });

    const harness = createProductionShellTestHarness({
      invokeRefreshRepoSnapshot: async () => repoStore.snapshot ?? snap,
    });
    const gen = repoStore.selectRepo('repo-r2-p1-07');
    repoStore.applySnapshot(snap, { generation: gen });
    harness.ui.selectedFilePath = 'src/guard.ts';

    const menuSync = createNativeMenuSynchronizer(
      harness.ui,
      harness.shellDerived,
    );

    const buildCurrentNativeMenuItems = () => {
      const built = buildNativeMenuSyncPayload({
        actionIds: APP_SHELL_NATIVE_MENU_ACTION_IDS,
        snapshot: repoStore.snapshot,
        repoId: repoStore.activeRepoId,
        selectionEpoch: repoStore.selectionGeneration,
        windowLabel: 'main',
        focusScope: 'working_copy',
        isTextInputFocused: false,
        isBusy: harness.shellDerived.isAnyOperationBusy,
        allowMessageOnlyAmend: false,
        hasSelection: harness.shellDerived.selectedFileEntry !== null,
        hasStagedChanges: repoStore.hasStagedChanges,
        hasUnstagedChanges: true,
        hasActiveOperation: false,
        hasUpstream: true,
        activeView: 'working_copy',
        diffViewMode: 'unified',
        ignoreWhitespace: false,
        sidebarVisible: true,
        amendActive: false,
        canAmendCurrentRepo: true,
        amendBaselineLoading: false,
        canCommitNow: harness.shellDerived.canCommitNow,
        canAiGenerateNow: harness.shellDerived.canAiGenerateNow,
        canFetchNow: harness.shellDerived.canFetchNow,
        canPullNow: harness.shellDerived.canPullNow,
        canPushNow: harness.shellDerived.canPushNow,
        canNewBranchNow: harness.shellDerived.canNewBranchNow,
        canCheckoutBranchNow: harness.shellDerived.canCheckoutBranchNow,
        isModalOpen: harness.shellDerived.isModalOpen,
        needsRecovery: harness.shellDerived.activeRepoNeedsRecovery,
        canStageNow: harness.shellDerived.canStageWorkingCopyNow,
        canUnstageNow: harness.shellDerived.canUnstageWorkingCopyNow,
        canContinueOperationNow: harness.shellDerived.canContinueOperationNow,
        canSkipOperationNow: harness.shellDerived.canSkipOperationNow,
        canAbortOperationNow: harness.shellDerived.canAbortOperationNow,
        canAmendToggleNow: harness.shellDerived.canAmendToggleNow,
        isCheckedFallback: () => false,
      });
      const parsed = JSON.parse(built.serialized) as {
        items: Array<{ id: string; enabled: boolean }>;
      };
      return new Map(parsed.items.map((item) => [item.id, item.enabled]));
    };

    let stageAllCalls = 0;
    let refreshCalls = 0;
    const actionEffects = buildShellActionEffects({
      getDiffViewMode: () => harness.ui.diffViewMode,
      setDiffViewMode: () => {},
      getIgnoreWhitespace: () => harness.ui.ignoreWhitespace,
      setIgnoreWhitespace: () => {},
      getSidebarVisible: () => true,
      setSidebarVisible: () => {},
      getSettingsOpen: () => false,
      setSettingsOpen: () => {},
      getRepoIdentitySaving: () => false,
      getOpenQuicklyOpen: () => harness.ui.openQuicklyOpen,
      openOpenQuicklyPanel: () => {},
      closeOpenQuicklyPanel: () => {},
      getShellNotice: () => harness.ui.activeShellNotice,
      setShellNotice: (n) => harness.ui.setShellNotice(n),
      getSelectedFileEntry: () => harness.shellDerived.selectedFileEntry,
      getIsAnyOperationBusy: () => harness.shellDerived.isAnyOperationBusy,
      isModalOpen: () => harness.ui.isModalOpen(),
      isWorkingCopyWriteBlocked: () =>
        harness.shellDerived.isWorkingCopyWriteBlocked,
      getActivePullStrategy: () => 'merge',
      getStageablePaths,
      getUnstageablePaths,
      switchToWorkingCopyView: () => {},
      switchToHistoryView: () => {},
      switchToBookmarksView: () => {},
      handleToggleAmendAction: async () => {},
      handleCommitAction: async () => {},
      runStageOrUnstagePaths: async (kind, paths) => {
        stageAllCalls += 1;
        await harness.repoWrite.runStageOrUnstagePaths(kind, paths);
      },
      runRepoOperationExit: async () => {},
      runSyncFetch: async () => {},
      runSyncPull: async () => {},
      runSyncPush: async () => {},
      openNewBranchDialog: () => {},
      openCheckoutBranchDialog: () => {},
      openCloneDialogFromAction: () => {},
      minimizeNativeWindow: async () => {},
      flushAndCloseNativeWindow: async () => {},
    });

    const toolbarCtrl = createToolbarController({
      actions: actionsStore,
      bindStoreImmediately: false,
      deliveredWaves: APP_SHELL_DELIVERED_WAVES,
      deliveredActionIds: APP_SHELL_DELIVERED_ACTION_IDS,
      getContext: () => ({
        focusScope: 'working_copy',
        isTextInputFocused: false,
        hasRepo: true,
        hasSelection: true,
        hasStagedChanges: true,
        hasUnstagedChanges: true,
        hasActiveOperation: false,
        hasUpstream: true,
        isBusy: harness.shellDerived.isAnyOperationBusy,
      }),
      isActionAllowedByHost: (actionId) =>
        isToolbarActionAllowedByHost(actionId, {
          snapshot: repoStore.snapshot,
          canFetch: harness.shellDerived.canFetchNow,
          canPull: harness.shellDerived.canPullNow,
          canPush: harness.shellDerived.canPushNow,
          canNewBranch: harness.shellDerived.canNewBranchNow,
          canCheckoutBranch: harness.shellDerived.canCheckoutBranchNow,
          isModalOpen: harness.shellDerived.isModalOpen,
          needsRecovery: harness.shellDerived.activeRepoNeedsRecovery,
          isSyncWriteBlocked: harness.shellDerived.isSyncWriteBlocked,
          isWorkingCopyWriteBlocked:
            harness.shellDerived.isWorkingCopyWriteBlocked,
        }),
      onRefreshRepo: async () => {
        refreshCalls += 1;
      },
    });
    const unregStageAll = toolbarCtrl.registerActionHandler(
      'working_copy.stage_all',
      async () => {
        await actionEffects.onStageAll();
      },
    );

    const keyboardCtrl = createKeyboardFocusController({
      focusStore: harness.appFocusStore,
      isModalOpen: () => harness.ui.isModalOpen(),
      getKeyboardPlatform: () => 'macos',
      getActiveView: () => 'working_copy',
      getActiveToolbarController: () => toolbarCtrl,
      getSelectedFileEntry: () => harness.shellDerived.selectedFileEntry,
      getAllowMessageOnlyAmendNow: () => false,
      getHasUpstream: () => true,
      getIsAnyOperationBusy: () => harness.shellDerived.isAnyOperationBusy,
      getIsRepoNeedsRecovery: () => harness.shellDerived.activeRepoNeedsRecovery,
      getIsWorkingCopyWriteBlocked: () =>
        harness.shellDerived.isWorkingCopyWriteBlocked,
      getCanFetchNow: () => harness.shellDerived.canFetchNow,
      getCanPullNow: () => harness.shellDerived.canPullNow,
      getCanPushNow: () => harness.shellDerived.canPushNow,
      getCanNewBranchNow: () => harness.shellDerived.canNewBranchNow,
      getCanCheckoutBranchNow: () => harness.shellDerived.canCheckoutBranchNow,
      getCanCommitNow: () => harness.shellDerived.canCommitNow,
      getCanAiGenerateNow: () => harness.shellDerived.canAiGenerateNow,
      getActivePullStrategy: () => 'merge',
      runSyncFetch: async () => {},
      runSyncPull: async () => {},
      runSyncPush: async () => {},
      openCloneDialogFromAction: () => {},
      switchToWorkingCopyView: () => {},
      switchToBookmarksView: () => {},
      switchToHistoryView: () => {},
      openNewBranchDialog: () => {},
      openCheckoutBranchDialog: () => {},
      handleToggleAmendAction: async () => {},
      handleCommitAction: async () => {},
    });

    try {
      // === 场景 A：Hunk 确认框打开（ui.isModalOpen() === true）===
      harness.slotBindings.diffViewerProps.onHunkModalOpenChange(true);
      expect(harness.ui.isModalOpen()).toBe(true);

      // 1. 原生菜单同步：working_copy.stage_all / unstage_all / toggle_stage_selected / commit / branch.new 均为 false，repo.refresh 为 true
      menuSync.syncNow();
      const modalMenuMap = buildCurrentNativeMenuItems();
      expect(modalMenuMap.get('working_copy.stage_all')).toBe(false);
      expect(modalMenuMap.get('working_copy.unstage_all')).toBe(false);
      expect(modalMenuMap.get('working_copy.toggle_stage_selected')).toBe(false);
      expect(modalMenuMap.get('repo.commit')).toBe(false);
      expect(modalMenuMap.get('branch.new')).toBe(false);
      expect(modalMenuMap.get('repo.refresh')).toBe(true);

      // 2. 工具栏控制器原生菜单派发 & 注册动作 & 全局快捷键均拒绝 Stage All
      const modalDispatch = await toolbarCtrl.dispatch(
        'working_copy.stage_all',
        'native_menu',
      );
      expect(modalDispatch.executed).toBe(false);
      expect(modalDispatch.reason).toBe('capability_disabled');

      await actionEffects.onStageAll();
      keyboardCtrl.handleGlobalKeyDown({
        key: 'e',
        code: 'KeyE',
        metaKey: true,
        shiftKey: true,
        ctrlKey: false,
        altKey: false,
        repeat: false,
        defaultPrevented: false,
        preventDefault() {},
      } as KeyboardEvent);
      expect(stageAllCalls).toBe(0);

      // 3. 最终写入口兜底：无关背景 Stage / Stage Hunk / AppendGitignore 一律被拒
      await expect(
        harness.repoWrite.runStageOrUnstagePaths('stage', ['src/guard.ts']),
      ).rejects.toMatchObject({
        code: 'InvalidInput',
        details: { blockedByModal: true },
      });
      await expect(
        harness.workingCopyM12.applyHunk({
          repoId: 'repo-r2-p1-07',
          repoPath: 'src/guard.ts',
          basis: 'Unstaged',
          action: 'Stage',
          hunkIndex: 0,
          hunkId: 'hunk-0',
          sourceFingerprint: 'sha256:fp-guard',
          ignoreWhitespace: false,
          operationId: 'op-bg-stage-hunk',
          expectedStateVersion: 4,
          expectedIndexVersion: 3,
        }),
      ).rejects.toMatchObject({
        code: 'InvalidInput',
        details: { blockedByModal: true },
      });

      // 4. 用户正在 Hunk 确认框确认的 Discard Hunk 提交必须正常放行
      const discardAllowedSnap = await harness.workingCopyM12.applyHunk({
        repoId: 'repo-r2-p1-07',
        repoPath: 'src/guard.ts',
        basis: 'Unstaged',
        action: 'Discard',
        hunkIndex: 0,
        hunkId: 'hunk-0',
        sourceFingerprint: 'sha256:fp-guard',
        ignoreWhitespace: false,
        operationId: 'op-confirmed-discard-hunk',
        expectedStateVersion: 4,
        expectedIndexVersion: 3,
      });
      expect(discardAllowedSnap.stateVersion).toBe(5);

      harness.slotBindings.diffViewerProps.onHunkModalOpenChange(false);
      expect(harness.ui.isModalOpen()).toBe(false);

      // === 场景 B：前端补偿刷新失败建立恢复锁（后端无锁，仅前端上报恢复锁）===
      harness.slotBindings.fileListProps.onRecoveryBlockChange({
        repoId: 'repo-r2-p1-07',
        selectionGeneration: repoStore.selectionGeneration,
        blocked: true,
        reason: '前端补偿刷新失败，需手动刷新核对',
      });
      expect(harness.shellDerived.activeRepoNeedsRecovery).toBe(true);

      // 1. 原生菜单同步：写项全禁用，repo.refresh 保持可用
      const recoveryMenuMap = buildCurrentNativeMenuItems();
      expect(recoveryMenuMap.get('working_copy.stage_all')).toBe(false);
      expect(recoveryMenuMap.get('working_copy.unstage_all')).toBe(false);
      expect(recoveryMenuMap.get('working_copy.toggle_stage_selected')).toBe(
        false,
      );
      expect(recoveryMenuMap.get('repo.commit')).toBe(false);
      expect(recoveryMenuMap.get('branch.new')).toBe(false);
      expect(recoveryMenuMap.get('remote.push')).toBe(false);
      expect(recoveryMenuMap.get('repo.refresh')).toBe(true);

      // 2. 工具栏/原生菜单/快捷键/注册动作拦截 Stage All，同时保留 Refresh 可执行
      const recStageDispatch = await toolbarCtrl.dispatch(
        'working_copy.stage_all',
        'native_menu',
      );
      expect(recStageDispatch.executed).toBe(false);
      expect(recStageDispatch.reason).toBe('capability_disabled');

      const recRefreshDispatch = await toolbarCtrl.dispatch(
        'repo.refresh',
        'toolbar_button',
      );
      expect(recRefreshDispatch.executed).toBe(true);
      expect(refreshCalls).toBe(1);

      const kbCtxDuringRecovery = keyboardCtrl.buildActionContext(
        'working_copy',
        false,
      );
      expect(kbCtxDuringRecovery.hasUnstagedChanges).toBe(false);
      expect(kbCtxDuringRecovery.hasStagedChanges).toBe(false);
      expect(kbCtxDuringRecovery.hasSelection).toBe(false);
      expect(kbCtxDuringRecovery.isBusy).toBe(false);

      await actionEffects.onStageAll();
      expect(stageAllCalls).toBe(0);

      // 3. 最终写入口兜底拒绝全部写请求，但显式刷新正常放行并解除恢复锁
      await expect(
        harness.repoWrite.runStageOrUnstagePaths('stage', ['src/guard.ts']),
      ).rejects.toMatchObject({
        code: 'StaleState',
        details: { needsRecovery: true, blockedByRecoveryLock: true },
      });
      await expect(
        harness.workingCopyM12.applyHunk({
          repoId: 'repo-r2-p1-07',
          repoPath: 'src/guard.ts',
          basis: 'Unstaged',
          action: 'Stage',
          hunkIndex: 0,
          hunkId: 'hunk-0',
          sourceFingerprint: 'sha256:fp-guard',
          ignoreWhitespace: false,
          operationId: 'op-rec-blocked-hunk',
          expectedStateVersion: 5,
          expectedIndexVersion: 4,
        }),
      ).rejects.toMatchObject({
        code: 'StaleState',
        details: { needsRecovery: true, blockedByRecoveryLock: true },
      });
      expect(
        ipcLog.filter((item) => item.command === IPC_COMMANDS.REPO_STAGE_PATHS),
      ).toHaveLength(0);

      // 显式刷新放行并解除恢复锁（同版本 v5 亦能成功接纳解锁）
      const refreshOutcome = await harness.workingCopyM12.refreshRepoForM12({
        repoId: 'repo-r2-p1-07',
        selectionGeneration: repoStore.selectionGeneration,
      });
      expect(refreshOutcome.ok).toBe(true);
      expect(harness.shellDerived.activeRepoNeedsRecovery).toBe(false);
      const afterRecoveryMenuMap = buildCurrentNativeMenuItems();
      expect(afterRecoveryMenuMap.get('working_copy.stage_all')).toBe(true);
    } finally {
      unregStageAll();
      toolbarCtrl.dispose();
    }
  });
});

describe('12B.3 第 4 轮 5 项 P1 定点回归（R3-P1-01 .. R3-P1-05）', () => {
  function invokeSavedClickListeners(
    el: InMemoryElement,
    listeners: Array<(...args: unknown[]) => unknown>,
  ): void {
    for (const fn of listeners) {
      fn({
        type: 'click',
        target: el,
        currentTarget: el,
        preventDefault() {},
        stopPropagation() {},
      });
    }
    flushSync();
  }

  function makeRefTreeWithUpstream(
    repoId: string,
    stateVersion: number,
    headOid = '1111111111111111111111111111111111111111',
  ): RefTreeSnapshot {
    return {
      repoId,
      stateVersion,
      headRef: 'refs/heads/main',
      headOid,
      dirty: true,
      lastFetchTimestampMs: 1_700_000_000_000,
      localBranches: [
        {
          kind: 'LocalBranch',
          fullName: 'refs/heads/main',
          shortName: 'main',
          targetOid: headOid,
          isHead: true,
          upstreamFullName: 'refs/remotes/origin/main',
          aheadBehind: {
            ahead: 1,
            behind: 1,
            diverged: true,
          },
          remoteName: null,
        },
      ],
      remoteBranches: [
        {
          kind: 'RemoteBranch',
          fullName: 'refs/remotes/origin/main',
          shortName: 'origin/main',
          targetOid: '2222222222222222222222222222222222222222',
          isHead: false,
          upstreamFullName: null,
          aheadBehind: null,
          remoteName: 'origin',
        },
      ],
      tags: [],
    };
  }

  it('R3-P1-01：HunkDiscardDialog、FileDiscardDialog 与 FileMenu 旧监听器在“打开 A -> 保存监听器 -> 取消并切至 B 再打开 B -> 回放 A 旧监听器”后写请求数严格为 0', async () => {
    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    try {
      const ClientDiffViewer = await compileClientSvelteComponent<
        Record<string, unknown>
      >('src/components/diff-viewer/DiffViewer.svelte', host.renderer);
      const ClientFileList = await compileClientSvelteComponent<
        Record<string, unknown>
      >('src/components/working-copy/FileList.svelte', host.renderer);

      // 1. HunkDiscardDialog 旧确认监听器回放 -> repo_apply_hunk 严格为 0
      const applyHunkCalls: ApplyHunkRequest[] = [];
      const diffCtrl = createDiffViewerController({
        fetcher: async (req) =>
          makeTextDiff({
            repoId: req.repoId,
            repoPath: req.repoPath,
            basis: req.basis,
            stateVersion: req.stateVersion,
            indexVersion: req.indexVersion,
            requestId: req.requestId ?? 'req-r3-p1-01',
            sourceFingerprint: `sha256:fp-${req.repoPath}`,
          }),
      });
      await diffCtrl.setTarget({
        repoId: 'repo-r3-01',
        repoPath: 'src/a.ts',
        displayPath: 'src/a.ts',
        stateVersion: 4,
        indexVersion: 2,
      });

      const diffRoot = host.createHostRoot();
      const mountedDiff = mount(ClientDiffViewer, {
        target: diffRoot,
        renderer: host.renderer,
        props: {
          controller: diffCtrl,
          selectionGeneration: 1,
          onApplyHunk: async (req: ApplyHunkRequest) => {
            applyHunkCalls.push(req);
            return makeSnapshot({ repoId: req.repoId, stateVersion: 5 });
          },
        },
      });
      flushSync();

      // 打开 A 的 HunkDiscardDialog 并保存旧确认按钮监听器
      host.dispatchEvent(
        host.findByTestId(diffRoot, 'hunk-action-discard-0')!,
        'click',
      );
      flushSync();
      const oldHunkConfirmBtnA = host.findByTestId(
        diffRoot,
        'hunk-discard-confirm-btn',
      )!;
      expect(oldHunkConfirmBtnA).not.toBeNull();
      const savedHunkConfirmListenersA = [
        ...(oldHunkConfirmBtnA.listeners.get('click') ?? []),
      ];
      expect(savedHunkConfirmListenersA.length).toBeGreaterThan(0);

      // 取消 A，切换至 B 并打开 B 的 HunkDiscardDialog
      host.dispatchEvent(
        host.findByTestId(diffRoot, 'hunk-discard-cancel-btn')!,
        'click',
      );
      flushSync();
      expect(host.findByTestId(diffRoot, 'hunk-discard-dialog')).toBeNull();

      await diffCtrl.setTarget({
        repoId: 'repo-r3-01',
        repoPath: 'src/b.ts',
        displayPath: 'src/b.ts',
        stateVersion: 4,
        indexVersion: 2,
      });
      flushSync();
      host.dispatchEvent(
        host.findByTestId(diffRoot, 'hunk-action-discard-0')!,
        'click',
      );
      flushSync();
      expect(host.findByTestId(diffRoot, 'hunk-discard-dialog')).not.toBeNull();
      expect(
        readNodeText(
          host.findByTestId(diffRoot, 'hunk-discard-target-path')!,
        ),
      ).toContain('src/b.ts');

      // 回放 A 的旧确认监听器：严禁触发 repo_apply_hunk，且 B 对话框保持打开
      invokeSavedClickListeners(oldHunkConfirmBtnA, savedHunkConfirmListenersA);
      await flushMicrotasks();
      flushSync();
      expect(applyHunkCalls).toHaveLength(0);
      expect(host.findByTestId(diffRoot, 'hunk-discard-dialog')).not.toBeNull();

      // 验证 B 当前的新确认按钮仍正常工作
      host.dispatchEvent(
        host.findByTestId(diffRoot, 'hunk-discard-confirm-btn')!,
        'click',
      );
      await flushMicrotasks();
      flushSync();
      expect(applyHunkCalls).toHaveLength(1);
      expect(applyHunkCalls[0].repoPath).toBe('src/b.ts');

      unmount(mountedDiff);
      diffCtrl.dispose();

      // 2. FileDiscardDialog 旧最终确认监听器回放 -> repo_discard_files 严格为 0
      const entryA = makeFileEntry({
        repoPath: 'src/file-a.ts',
        displayPath: 'src/file-a.ts',
        indexStatus: 'Unmodified',
        worktreeStatus: 'Modified',
      });
      const entryB = makeFileEntry({
        repoPath: 'src/file-b.ts',
        displayPath: 'src/file-b.ts',
        indexStatus: 'Unmodified',
        worktreeStatus: 'Modified',
      });
      const discardCalls: DiscardFilesRequest[] = [];
      const stageCalls: string[][] = [];

      const fileRoot = host.createHostRoot();
      const mountedFiles = mount(ClientFileList, {
        target: fileRoot,
        renderer: host.renderer,
        props: {
          repoId: 'repo-r3-01',
          selectionGeneration: 1,
          files: [entryA, entryB],
          stateVersion: 4,
          indexVersion: 2,
          worktreePath: '/workspace/turret',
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
          onStagePaths: async (paths: string[]) => {
            stageCalls.push(paths);
          },
          onPrepareDiscardFiles: async (
            req: PrepareDiscardFilesRequest,
          ): Promise<PrepareDiscardFilesResponse> => ({
            repoId: req.repoId,
            stateVersion: 4,
            indexVersion: 2,
            expectedTargets: req.paths.map((p, idx) => ({
              repoPath: p,
              kind: 'RegularFile',
              contentSha256: TEST_SHA256,
              preparationToken: `prep-token-${p}-${idx}`,
            })),
          }),
          onDiscardFiles: async (
            req: DiscardFilesRequest,
          ): Promise<DiscardFilesResponse> => {
            discardCalls.push(req);
            return {
              snapshot: makeSnapshot({
                repoId: req.repoId,
                stateVersion: 5,
                indexVersion: 2,
                files: [entryA],
              }),
              results: req.paths.map((repoPath) => ({
                repoPath,
                kind: 'RestoredTracked',
              })),
            };
          },
        },
      });
      flushSync();

      const fileRows = host.findAllByTestId(fileRoot, 'file-list-file-row');
      expect(fileRows).toHaveLength(2);
      const rowA = fileRows.find(
        (node) => node.getAttribute('data-repo-path') === 'src/file-a.ts',
      )!;
      const rowB = fileRows.find(
        (node) => node.getAttribute('data-repo-path') === 'src/file-b.ts',
      )!;

      // 打开 A 的 FileDiscardDialog 并保存旧最终确认监听器
      host.dispatchEvent(rowA, 'contextmenu', { clientX: 20, clientY: 30 });
      flushSync();
      host.dispatchEvent(
        host.findByTestId(fileRoot, 'file-menu-action-discard')!,
        'click',
      );
      await flushMicrotasks();
      flushSync();

      const oldFileConfirmBtnA = host.findByTestId(
        fileRoot,
        'file-discard-confirm-btn',
      )!;
      expect(oldFileConfirmBtnA).not.toBeNull();
      const savedFileConfirmListenersA = [
        ...(oldFileConfirmBtnA.listeners.get('click') ?? []),
      ];
      expect(savedFileConfirmListenersA.length).toBeGreaterThan(0);

      // 取消 A，再打开 B 的 FileDiscardDialog
      host.dispatchEvent(
        host.findByTestId(fileRoot, 'file-discard-cancel-btn')!,
        'click',
      );
      flushSync();
      expect(host.findByTestId(fileRoot, 'file-discard-dialog')).toBeNull();

      host.dispatchEvent(rowB, 'contextmenu', { clientX: 20, clientY: 60 });
      flushSync();
      host.dispatchEvent(
        host.findByTestId(fileRoot, 'file-menu-action-discard')!,
        'click',
      );
      await flushMicrotasks();
      flushSync();
      expect(host.findByTestId(fileRoot, 'file-discard-dialog')).not.toBeNull();

      // 回放 A 的旧最终确认监听器：repo_discard_files 严格为 0，且 B 对话框保持打开
      invokeSavedClickListeners(oldFileConfirmBtnA, savedFileConfirmListenersA);
      await flushMicrotasks();
      flushSync();
      expect(discardCalls).toHaveLength(0);
      expect(host.findByTestId(fileRoot, 'file-discard-dialog')).not.toBeNull();

      // 关闭 B 的对话框，转入第 3 类：FileMenu 旧 Stage 监听器回放 -> repo_stage_paths 严格为 0
      host.dispatchEvent(
        host.findByTestId(fileRoot, 'file-discard-cancel-btn')!,
        'click',
      );
      flushSync();

      // 打开 A 的右键菜单并保存旧 Stage 监听器
      host.dispatchEvent(rowA, 'contextmenu', { clientX: 20, clientY: 30 });
      flushSync();
      const oldMenuStageBtnA = host.findByTestId(
        fileRoot,
        'file-menu-action-stage',
      )!;
      expect(oldMenuStageBtnA).not.toBeNull();
      const savedMenuStageListenersA = [
        ...(oldMenuStageBtnA.listeners.get('click') ?? []),
      ];
      expect(savedMenuStageListenersA.length).toBeGreaterThan(0);

      // 取消关闭 A 的菜单，再打开 B 的右键菜单
      host.dispatchEvent(
        host.findByTestId(fileRoot, 'file-context-menu')!,
        'keydown',
        { key: 'Escape' },
      );
      flushSync();
      expect(host.findByTestId(fileRoot, 'file-context-menu')).toBeNull();

      host.dispatchEvent(rowB, 'contextmenu', { clientX: 20, clientY: 60 });
      flushSync();
      const menuB = host.findByTestId(fileRoot, 'file-context-menu')!;
      expect(menuB.getAttribute('data-target-path')).toBe('src/file-b.ts');

      // 回放 A 的旧 Stage 监听器：repo_stage_paths 严格为 0，且 B 菜单保持打开
      invokeSavedClickListeners(oldMenuStageBtnA, savedMenuStageListenersA);
      await flushMicrotasks();
      flushSync();
      expect(stageCalls).toHaveLength(0);
      expect(
        host
          .findByTestId(fileRoot, 'file-context-menu')
          ?.getAttribute('data-target-path'),
      ).toBe('src/file-b.ts');

      // 验证点击 B 当前的 Stage 菜单项正常工作
      host.dispatchEvent(
        host.findByTestId(fileRoot, 'file-menu-action-stage')!,
        'click',
      );
      await flushMicrotasks();
      flushSync();
      expect(stageCalls).toEqual([['src/file-b.ts']]);

      unmount(mountedFiles);
    } finally {
      restoreGlobals();
    }
  });

  it('R3-P1-02：StaleState 与结构化 needsRecovery: true 触发补偿刷新后，同目标重拉返回错误 requestId 被控制器拒收（保留旧 activeDiff）时绝不误报成功且保留恢复锁', async () => {
    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    try {
      const ClientDiffViewer = await compileClientSvelteComponent<
        Record<string, unknown>
      >('src/components/diff-viewer/DiffViewer.svelte', host.renderer);

      const runRejectedReloadCase = async (
        scenario: 'stale' | 'needs_recovery',
      ): Promise<void> => {
        const repoId = `repo-r3-p1-02-${scenario}`;
        const entry = makeFileEntry({
          repoPath: 'src/target.ts',
          indexStatus: 'Unmodified',
          worktreeStatus: 'Modified',
        });
        const snapV4 = makeSnapshot({
          repoId,
          stateVersion: 4,
          indexVersion: 2,
          files: [entry],
        });

        let fetchCount = 0;
        let applyCount = 0;
        setIpcTransportAdapter({
          async invoke<T>(command: string): Promise<T> {
            if (command === IPC_COMMANDS.REPO_APPLY_HUNK) {
              applyCount += 1;
              if (scenario === 'stale') {
                throw {
                  code: 'StaleState',
                  message: 'Hunk source fingerprint stale',
                  retryable: true,
                  details: null,
                  latestStateVersion: 4,
                  latestIndexVersion: 2,
                } satisfies CommandError;
              }
              throw {
                code: 'IoError',
                message: 'Write succeeded but post-write rescan failed',
                retryable: true,
                details: {
                  needsRecovery: true,
                  writeSucceeded: true,
                  rescanError: 'post-write rescan io error',
                },
                latestStateVersion: 4,
                latestIndexVersion: 2,
              } satisfies CommandError;
            }
            throw new Error(`unexpected command: ${command}`);
          },
        });

        const harness = createProductionShellTestHarness({
          invokeRefreshRepoSnapshot: async () => snapV4,
        });
        const gen = repoStore.selectRepo(repoId);
        repoStore.applySnapshot(snapV4, { generation: gen });
        harness.ui.selectedFilePath = 'src/target.ts';

        const ctrl = createDiffViewerController({
          fetcher: async (req) => {
            fetchCount += 1;
            // 首屏加载返回正确 requestId；后续同目标补偿重拉故意返回错误 requestId 触发 request_id_mismatch 拒收（保留旧 activeDiff）
            return makeTextDiff({
              repoId: req.repoId,
              repoPath: req.repoPath,
              basis: req.basis,
              stateVersion: req.stateVersion,
              indexVersion: req.indexVersion,
              requestId:
                fetchCount === 1
                  ? (req.requestId ?? 'req-initial')
                  : 'req-wrong-mismatched-id',
              sourceFingerprint: 'sha256:fp-r3-p1-02-v4',
            });
          },
        });

        const root = host.createHostRoot();
        const mounted = mount(ClientDiffViewer, {
          target: root,
          renderer: host.renderer,
          props: {
            controller: ctrl,
            get target() {
              return harness.slotBindings.diffViewerProps.target;
            },
            get fileStatus() {
              return harness.slotBindings.diffViewerProps.fileStatus;
            },
            get selectionGeneration() {
              return harness.slotBindings.diffViewerProps.selectionGeneration;
            },
            get hunkRecoveryBlocked() {
              return harness.slotBindings.diffViewerProps.hunkRecoveryBlocked;
            },
            get hunkRecoveryReason() {
              return harness.slotBindings.diffViewerProps.hunkRecoveryReason;
            },
            get refreshSuccessGeneration() {
              return harness.slotBindings.diffViewerProps
                .refreshSuccessGeneration;
            },
            get refreshAttemptGeneration() {
              return harness.slotBindings.diffViewerProps
                .refreshAttemptGeneration;
            },
            enableHunkActions: true,
            onApplyHunk: harness.slotBindings.diffViewerProps.onApplyHunk,
            onRefreshAfterHunk:
              harness.slotBindings.diffViewerProps.onRefreshAfterHunk,
            onHunkFeedback: harness.slotBindings.diffViewerProps.onHunkFeedback,
            onRecoveryBlockChange:
              harness.slotBindings.diffViewerProps.onRecoveryBlockChange,
          },
        });
        await flushMicrotasks();
        flushSync();

        expect(fetchCount).toBe(1);
        expect(ctrl.getState().activeDiff?.stateVersion).toBe(4);
        expect(ctrl.getState().acceptedDiffGeneration).toBe(1);

        host.dispatchEvent(
          host.findByTestId(root, 'hunk-action-stage-0')!,
          'click',
        );
        await flushMicrotasks(24);
        flushSync();

        expect(applyCount).toBe(1);
        expect(fetchCount).toBe(2);
        // 控制器拒收了错误 requestId 的响应并保留旧 activeDiff，且接纳代次未推进
        expect(ctrl.getState().activeDiff?.stateVersion).toBe(4);
        expect(ctrl.getState().lastDroppedReason).toBe('request_id_mismatch');
        expect(ctrl.getState().acceptedDiffGeneration).toBe(1);

        const feedbackEl = host.findByTestId(root, 'diff-hunk-feedback')!;
        expect(feedbackEl.getAttribute('data-feedback-level')).toBe('error');
        expect(feedbackEl.getAttribute('data-needs-recovery')).toBe('true');
        const feedbackText = readNodeText(feedbackEl);
        expect(feedbackText).toContain('自动补偿刷新失败');
        expect(feedbackText).toContain('request_id_mismatch');
        expect(feedbackText).not.toContain('已刷新最新差异');
        expect(feedbackText).not.toContain('已完成补偿刷新并恢复仓库最新状态');

        // 恢复锁在主壳与 DiffViewer 两端均严格保留，Hunk 按钮保持禁用且再次点击零写请求
        expect(harness.shellDerived.activeRepoNeedsRecovery).toBe(true);
        expect(
          harness.repoOperationState.isRepoNeedsRecovery(repoId, gen),
        ).toBe(true);
        const stageBtnAfter = host.findByTestId(root, 'hunk-action-stage-0')!;
        expect(stageBtnAfter.getAttribute('aria-disabled')).toBe('true');
        host.dispatchEvent(stageBtnAfter, 'click');
        await flushMicrotasks();
        expect(applyCount).toBe(1);

        unmount(mounted);
        ctrl.dispose();
      };

      await runRejectedReloadCase('stale');
      await runRejectedReloadCase('needs_recovery');
    } finally {
      restoreGlobals();
    }
  });

  it('R3-P1-03：生产主壳绑定与内置 diffViewerController 下，StaleState 与 needsRecovery: true 自动补偿接纳同版本同指纹新 Diff 后立即恢复可用且拒绝旧代次监听器，且手动刷新同版本可从作废态恢复', async () => {
    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    try {
      const ClientDiffViewer = await compileClientSvelteComponent<
        Record<string, unknown>
      >('src/components/diff-viewer/DiffViewer.svelte', host.renderer);

      // (a) StaleState 与 needsRecovery: true 分别触发自动补偿刷新并接纳同版本、同指纹新 Diff
      for (const scenario of ['stale', 'needs_recovery'] as const) {
        const repoId = `repo-r3-p1-03-${scenario}`;
        const entry = makeFileEntry({
          repoPath: 'src/same-fp.ts',
          indexStatus: 'Unmodified',
          worktreeStatus: 'Modified',
        });
        const snapV4 = makeSnapshot({
          repoId,
          stateVersion: 4,
          indexVersion: 3,
          files: [entry],
        });

        let applyCount = 0;
        let diffFetchCount = 0;
        setIpcTransportAdapter({
          async invoke<T>(command: string): Promise<T> {
            if (command === IPC_COMMANDS.REPO_APPLY_HUNK) {
              applyCount += 1;
              if (applyCount === 1) {
                if (scenario === 'stale') {
                  throw {
                    code: 'StaleState',
                    message: 'Hunk stale state',
                    retryable: true,
                    details: null,
                    latestStateVersion: 4,
                    latestIndexVersion: 3,
                  } satisfies CommandError;
                }
                throw {
                  code: 'IoError',
                  message: 'post-write rescan failed',
                  retryable: true,
                  details: {
                    needsRecovery: true,
                    writeSucceeded: true,
                    rescanError: 'rescan timeout',
                  },
                  latestStateVersion: 4,
                  latestIndexVersion: 3,
                } satisfies CommandError;
              }
              return makeSnapshot({
                ...snapV4,
                stateVersion: 5,
                indexVersion: 4,
              }) as T;
            }
            throw new Error(`unexpected command: ${command}`);
          },
        });

        const harness = createProductionShellTestHarness({
          invokeRefreshRepoSnapshot: async () => snapV4,
        });
        const gen = repoStore.selectRepo(repoId);
        repoStore.applySnapshot(snapV4, { generation: gen });
        harness.ui.selectedFilePath = 'src/same-fp.ts';

        const root = host.createHostRoot();
        // 使用生产主壳绑定 + 内置 diffViewerController（不传 controller、不传受控 diff）
        const mounted = mount(ClientDiffViewer, {
          target: root,
          renderer: host.renderer,
          props: {
            get target() {
              return harness.slotBindings.diffViewerProps.target;
            },
            get fileStatus() {
              return harness.slotBindings.diffViewerProps.fileStatus;
            },
            get selectionGeneration() {
              return harness.slotBindings.diffViewerProps.selectionGeneration;
            },
            get hunkRecoveryBlocked() {
              return harness.slotBindings.diffViewerProps.hunkRecoveryBlocked;
            },
            get hunkRecoveryReason() {
              return harness.slotBindings.diffViewerProps.hunkRecoveryReason;
            },
            get refreshSuccessGeneration() {
              return harness.slotBindings.diffViewerProps
                .refreshSuccessGeneration;
            },
            get refreshAttemptGeneration() {
              return harness.slotBindings.diffViewerProps
                .refreshAttemptGeneration;
            },
            enableHunkActions: true,
            fetcher: async (req: DiffRequest) => {
              diffFetchCount += 1;
              // 每次均合法返回相同版本（v4/v3）且相同指纹（sha256:fp-identical-v4）的新 Diff 响应
              return makeTextDiff({
                repoId: req.repoId,
                repoPath: req.repoPath,
                basis: req.basis,
                stateVersion: req.stateVersion,
                indexVersion: req.indexVersion,
                requestId: req.requestId ?? `req-${diffFetchCount}`,
                sourceFingerprint: 'sha256:fp-identical-v4',
              });
            },
            onApplyHunk: harness.slotBindings.diffViewerProps.onApplyHunk,
            onRefreshAfterHunk:
              harness.slotBindings.diffViewerProps.onRefreshAfterHunk,
            onHunkFeedback: harness.slotBindings.diffViewerProps.onHunkFeedback,
            onRecoveryBlockChange:
              harness.slotBindings.diffViewerProps.onRecoveryBlockChange,
          },
        });
        await flushMicrotasks(8);
        flushSync();

        expect(diffFetchCount).toBe(1);
        const oldStageBtn = host.findByTestId(root, 'hunk-action-stage-0')!;
        expect(oldStageBtn.getAttribute('aria-disabled')).toBeNull();
        const savedOldListeners = [...(oldStageBtn.listeners.get('click') ?? [])];
        expect(savedOldListeners.length).toBeGreaterThan(0);

        // 触发首次写入失败 -> 自动补偿刷新重拉并接纳同版本同指纹新批次 Diff
        host.dispatchEvent(oldStageBtn, 'click');
        await flushMicrotasks(24);
        flushSync();

        expect(applyCount).toBe(1);
        expect(diffFetchCount).toBe(2);
        expect(harness.shellDerived.activeRepoNeedsRecovery).toBe(false);

        const freshStageBtn = host.findByTestId(root, 'hunk-action-stage-0')!;
        expect(freshStageBtn).not.toBe(oldStageBtn);
        expect(freshStageBtn.getAttribute('aria-disabled')).toBeNull();
        expect(freshStageBtn.disabled).toBe(false);

        // 旧代次按钮监听器回放必须被拒绝（0 新增写请求）
        invokeSavedClickListeners(oldStageBtn, savedOldListeners);
        await flushMicrotasks();
        expect(applyCount).toBe(1);

        // 新代次按钮可立即正常执行写请求
        host.dispatchEvent(freshStageBtn, 'click');
        await flushMicrotasks(10);
        flushSync();
        expect(applyCount).toBe(2);

        unmount(mounted);
      }

      // (b) 手动刷新返回同版本时，从作废态强制重拉新批次 Diff 并恢复 Hunk 可用
      {
        const repoId = 'repo-r3-p1-03-manual-same-ver';
        const entry = makeFileEntry({
          repoPath: 'src/manual-recover.ts',
          indexStatus: 'Unmodified',
          worktreeStatus: 'Modified',
        });
        const snapV4 = makeSnapshot({
          repoId,
          stateVersion: 4,
          indexVersion: 3,
          files: [entry],
        });

        let applyCount = 0;
        let diffFetchCount = 0;
        let rejectNextReload = true;
        setIpcTransportAdapter({
          async invoke<T>(command: string): Promise<T> {
            if (command === IPC_COMMANDS.REPO_APPLY_HUNK) {
              applyCount += 1;
              if (applyCount === 1) {
                throw {
                  code: 'StaleState',
                  message: 'stale diff',
                  retryable: true,
                  details: null,
                  latestStateVersion: 4,
                  latestIndexVersion: 3,
                } satisfies CommandError;
              }
              return makeSnapshot({
                ...snapV4,
                stateVersion: 5,
                indexVersion: 4,
              }) as T;
            }
            throw new Error(`unexpected command: ${command}`);
          },
        });

        const harness = createProductionShellTestHarness({
          invokeRefreshRepoSnapshot: async () => snapV4,
        });
        const gen = repoStore.selectRepo(repoId);
        repoStore.applySnapshot(snapV4, { generation: gen });
        harness.ui.selectedFilePath = 'src/manual-recover.ts';

        const root = host.createHostRoot();
        const mounted = mount(ClientDiffViewer, {
          target: root,
          renderer: host.renderer,
          props: {
            get target() {
              return harness.slotBindings.diffViewerProps.target;
            },
            get fileStatus() {
              return harness.slotBindings.diffViewerProps.fileStatus;
            },
            get selectionGeneration() {
              return harness.slotBindings.diffViewerProps.selectionGeneration;
            },
            get hunkRecoveryBlocked() {
              return harness.slotBindings.diffViewerProps.hunkRecoveryBlocked;
            },
            get hunkRecoveryReason() {
              return harness.slotBindings.diffViewerProps.hunkRecoveryReason;
            },
            get refreshSuccessGeneration() {
              return harness.slotBindings.diffViewerProps
                .refreshSuccessGeneration;
            },
            get refreshAttemptGeneration() {
              return harness.slotBindings.diffViewerProps
                .refreshAttemptGeneration;
            },
            enableHunkActions: true,
            fetcher: async (req: DiffRequest) => {
              diffFetchCount += 1;
              const wrongId = diffFetchCount === 2 && rejectNextReload;
              return makeTextDiff({
                repoId: req.repoId,
                repoPath: req.repoPath,
                basis: req.basis,
                stateVersion: req.stateVersion,
                indexVersion: req.indexVersion,
                requestId: wrongId
                  ? 'req-wrong-during-auto-refresh'
                  : (req.requestId ?? `req-ok-${diffFetchCount}`),
                sourceFingerprint: 'sha256:fp-manual-same-v4',
              });
            },
            onApplyHunk: harness.slotBindings.diffViewerProps.onApplyHunk,
            onRefreshAfterHunk:
              harness.slotBindings.diffViewerProps.onRefreshAfterHunk,
            onHunkFeedback: harness.slotBindings.diffViewerProps.onHunkFeedback,
            onRecoveryBlockChange:
              harness.slotBindings.diffViewerProps.onRecoveryBlockChange,
          },
        });
        await flushMicrotasks(8);
        flushSync();

        const oldStageBtn = host.findByTestId(root, 'hunk-action-stage-0')!;
        const savedOldListeners = [...(oldStageBtn.listeners.get('click') ?? [])];

        // 1. 触发 StaleState 且自动补偿重拉被拒收 -> 维持作废态 + 恢复锁，按钮禁用
        host.dispatchEvent(oldStageBtn, 'click');
        await flushMicrotasks(24);
        flushSync();
        expect(diffFetchCount).toBe(2);
        expect(
          host
            .findByTestId(root, 'hunk-action-stage-0')
            ?.getAttribute('aria-disabled'),
        ).toBe('true');

        // 2. 用户手动点击刷新，后端合法返回同版本 v4 -> 触发内置控制器强制重拉并接纳同版本同指纹新批次 -> 按钮立即恢复可用
        rejectNextReload = false;
        const refreshed = await harness.repoSnapshot.handleRefreshRepo(repoId);
        expect(refreshed?.stateVersion).toBe(4);
        harness.repoSnapshot.handleIncomingSnapshot(refreshed!);
        await flushMicrotasks(24);
        flushSync();

        expect(diffFetchCount).toBe(3);
        expect(harness.shellDerived.activeRepoNeedsRecovery).toBe(false);
        const recoveredBtn = host.findByTestId(root, 'hunk-action-stage-0')!;
        expect(recoveredBtn.getAttribute('aria-disabled')).toBeNull();
        expect(recoveredBtn.disabled).toBe(false);

        // 旧代次监听器依然被拒绝，新按钮可正常执行
        invokeSavedClickListeners(oldStageBtn, savedOldListeners);
        await flushMicrotasks();
        expect(applyCount).toBe(1);

        host.dispatchEvent(recoveredBtn, 'click');
        await flushMicrotasks(10);
        flushSync();
        expect(applyCount).toBe(2);

        unmount(mounted);
      }
    } finally {
      restoreGlobals();
    }
  });

  it('R3-P1-04：迟到的同版本引用树响应（真实 createRefsLoader + 挂载 FileList + 生产主壳绑定）绝不提前解除 working_copy 恢复锁，写入口保持阻断且累计 IPC 仍为 1', async () => {
    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    try {
      const ClientFileList = await compileClientSvelteComponent<
        Record<string, unknown>
      >('src/components/working-copy/FileList.svelte', host.renderer);

      const repoId = 'repo-r3-p1-04';
      const entry = makeFileEntry({
        repoPath: 'src/refs-race.ts',
        indexStatus: 'Unmodified',
        worktreeStatus: 'Modified',
      });
      const snapV4 = makeSnapshot({
        repoId,
        stateVersion: 4,
        indexVersion: 3,
        files: [entry],
      });

      const refsDeferred = createDeferred<RefTreeSnapshot>();
      let stageIpcCount = 0;

      setIpcTransportAdapter({
        async invoke<T>(command: string): Promise<T> {
          if (command === IPC_COMMANDS.REPO_LIST_REFS) {
            return (await refsDeferred.promise) as T;
          }
          if (command === IPC_COMMANDS.REPO_STAGE_PATHS) {
            stageIpcCount += 1;
            throw {
              code: 'IoError',
              message:
                "Write operation 'stage-r3-p1-04' succeeded, but post-write rescan failed and recovery is required: rescan io error",
              retryable: true,
              details: {
                needsRecovery: true,
                writeSucceeded: true,
                rescanError: 'rescan io error',
              },
              latestStateVersion: 4,
              latestIndexVersion: 3,
            } satisfies CommandError;
          }
          throw new Error(`unexpected command: ${command}`);
        },
      });

      const harness = createProductionShellTestHarness({
        useRealRefsLoader: true,
        invokeRefreshRepoSnapshot: async () => {
          throw {
            code: 'IoError',
            message: '自动补偿刷新失败',
            retryable: true,
            details: null,
          } satisfies CommandError;
        },
      });

      const gen = repoStore.selectRepo(repoId);
      repoStore.applySnapshot(snapV4, { generation: gen });

      const root = host.createHostRoot();
      const mounted = mount(ClientFileList, {
        target: root,
        renderer: host.renderer,
        props: {
          get repoId() {
            return harness.slotBindings.fileListProps.repoId;
          },
          get selectionGeneration() {
            return harness.slotBindings.fileListProps.selectionGeneration;
          },
          get files() {
            return harness.slotBindings.fileListProps.files;
          },
          get allowedActions() {
            return harness.slotBindings.fileListProps.allowedActions;
          },
          get isBusy() {
            return harness.slotBindings.fileListProps.isBusy;
          },
          get needsRecovery() {
            return harness.slotBindings.fileListProps.needsRecovery;
          },
          get recoveryReason() {
            return harness.slotBindings.fileListProps.recoveryReason;
          },
          get refreshSuccessGeneration() {
            return harness.slotBindings.fileListProps.refreshSuccessGeneration;
          },
          get worktreePath() {
            return harness.slotBindings.fileListProps.worktreePath;
          },
          get stateVersion() {
            return harness.slotBindings.fileListProps.stateVersion;
          },
          get indexVersion() {
            return harness.slotBindings.fileListProps.indexVersion;
          },
          onStagePaths: harness.slotBindings.fileListProps.onStagePaths,
          onUnstagePaths: harness.slotBindings.fileListProps.onUnstagePaths,
          onStageAll: harness.slotBindings.fileListProps.onStageAll,
          onUnstageAll: harness.slotBindings.fileListProps.onUnstageAll,
          onRequestRefresh: harness.slotBindings.fileListProps.onRequestRefresh,
          onFileMenuFeedback:
            harness.slotBindings.fileListProps.onFileMenuFeedback,
          onRecoveryBlockChange:
            harness.slotBindings.fileListProps.onRecoveryBlockChange,
        },
      });
      flushSync();

      // 1. 建锁前先发起引用树请求并暂缓返回
      const pendingRefsPromise = harness.refsLoader.loadRefsForActiveRepo(
        repoId,
        gen,
      );

      // 2. 右键 Stage 收到 needsRecovery: true 且补偿刷新失败 -> 建立 working_copy 恢复锁
      const row = host.findByTestId(root, 'file-list-file-row')!;
      host.dispatchEvent(row, 'contextmenu', { clientX: 20, clientY: 30 });
      flushSync();
      host.dispatchEvent(
        host.findByTestId(root, 'file-menu-action-stage')!,
        'click',
      );
      await flushMicrotasks(12);
      flushSync();

      expect(stageIpcCount).toBe(1);
      expect(
        harness.repoOperationState.isRepoNeedsRecovery(repoId, gen),
      ).toBe(true);
      expect(harness.shellDerived.activeRepoNeedsRecovery).toBe(true);
      expect(harness.shellDerived.canStageWorkingCopyNow).toBe(false);

      // 3. 释放建锁前挂起的同版本（v4）引用树响应
      refsDeferred.resolve(
        makeRefTreeWithUpstream(repoId, 4, snapV4.headOid ?? undefined),
      );
      const acceptedRefs = await pendingRefsPromise;
      await flushMicrotasks(8);
      flushSync();

      expect(acceptedRefs?.stateVersion).toBe(4);
      expect(harness.ui.repoRefs?.stateVersion).toBe(4);

      // 4. 迟到引用树响应绝不能提前解除 working_copy 恢复锁
      expect(
        harness.repoOperationState.isRepoNeedsRecovery(repoId, gen),
      ).toBe(true);
      expect(harness.shellDerived.activeRepoNeedsRecovery).toBe(true);
      expect(harness.shellDerived.canStageWorkingCopyNow).toBe(false);

      // 再次尝试经主壳写入口 Stage 与 Stage All 均被严格阻断，累计 IPC 仍为 1
      await expect(
        harness.repoWrite.runStageOrUnstagePaths('stage', ['src/refs-race.ts']),
      ).rejects.toMatchObject({
        code: 'StaleState',
        details: { needsRecovery: true, blockedByRecoveryLock: true },
      });

      const stageAllBtn = host.findByTestId(root, 'file-list-stage-all')!;
      expect(stageAllBtn.getAttribute('disabled')).not.toBeNull();
      host.dispatchEvent(stageAllBtn, 'click');
      await flushMicrotasks();

      host.dispatchEvent(row, 'contextmenu', { clientX: 20, clientY: 30 });
      flushSync();
      const stageMenuItem = host.findByTestId(root, 'file-menu-action-stage')!;
      expect(stageMenuItem.getAttribute('aria-disabled')).toBe('true');
      host.dispatchEvent(stageMenuItem, 'click');
      await flushMicrotasks();

      expect(stageIpcCount).toBe(1);
      unmount(mounted);
    } finally {
      restoreGlobals();
    }
  });

  it('R3-P1-05：存在有效非快进拒推提示且处于恢复锁或确认模态时，拒推「先 Pull 整合」禁用且零 repo_pull、原生菜单 Fetch 禁用且零 repo_fetch、原拒推提示保留且 Refresh 保持可用', async () => {
    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    try {
      const ClientToolbar = await compileClientSvelteComponent<
        Record<string, unknown>
      >('src/components/toolbar/Toolbar.svelte', host.renderer);

      const repoId = 'repo-r3-p1-05';
      const entry = makeFileEntry({
        repoPath: 'src/sync-guard.ts',
        indexStatus: 'Modified',
        worktreeStatus: 'Modified',
      });
      const snapV4 = makeSnapshot({
        repoId,
        stateVersion: 4,
        indexVersion: 3,
        files: [entry],
      });
      const refsV4 = makeRefTreeWithUpstream(
        repoId,
        4,
        snapV4.headOid ?? undefined,
      );

      let pullIpcCount = 0;
      let fetchIpcCount = 0;
      let pushIpcCount = 0;
      let refreshCount = 0;

      setIpcTransportAdapter({
        async invoke<T>(command: string): Promise<T> {
          if (command === IPC_COMMANDS.REPO_PULL) {
            pullIpcCount += 1;
            const res: SyncOperationResponse = {
              operationId: 'op-pull-r3-p1-05',
              snapshot: snapV4,
              refs: refsV4,
              rejectedNonFastForward: false,
              hasConflicts: false,
              diagnosticOutput: '',
            };
            return res as T;
          }
          if (command === IPC_COMMANDS.REPO_FETCH) {
            fetchIpcCount += 1;
            const res: SyncOperationResponse = {
              operationId: 'op-fetch-r3-p1-05',
              snapshot: snapV4,
              refs: refsV4,
              rejectedNonFastForward: false,
              hasConflicts: false,
              diagnosticOutput: '',
            };
            return res as T;
          }
          if (command === IPC_COMMANDS.REPO_PUSH) {
            pushIpcCount += 1;
            const res: SyncOperationResponse = {
              operationId: 'op-push-r3-p1-05',
              snapshot: snapV4,
              refs: refsV4,
              rejectedNonFastForward: false,
              hasConflicts: false,
              diagnosticOutput: '',
            };
            return res as T;
          }
          return snapV4 as T;
        },
      });

      const harness = createProductionShellTestHarness({
        useRealSyncOperations: true,
        invokeRefreshRepoSnapshot: async () => {
          refreshCount += 1;
          return snapV4;
        },
      });

      const gen = repoStore.selectRepo(repoId);
      repoStore.applySnapshot(snapV4, { generation: gen });
      harness.ui.repoRefs = refsV4;
      harness.ui.selectedFilePath = 'src/sync-guard.ts';

      // 建立有效非快进拒推提示
      harness.repoOperationState.setRepoNonFastForwardState(
        repoId,
        true,
        'remote contains work that you do not have locally',
        {
          operationId: 'sync-push-nff-r3-p1-05',
          selectionGeneration: gen,
          worktreePath: snapV4.worktreePath,
          gitDirPath: snapV4.gitDirPath,
          headKind: snapV4.headKind,
          branchName: snapV4.headBranch,
          headOid: snapV4.headOid,
        },
      );
      expect(harness.shellDerived.activePushRejectedNff).toBe(true);

      const toolbarRoot = host.createHostRoot();
      const mountedToolbar = mount(ClientToolbar, {
        target: toolbarRoot,
        renderer: host.renderer,
        props: {
          bindNativeMenu: false,
          get snapshot() {
            return harness.slotBindings.toolbarProps.snapshot;
          },
          get selectionEpoch() {
            return harness.slotBindings.toolbarProps.selectionEpoch;
          },
          get repoGeneration() {
            return harness.slotBindings.toolbarProps.repoGeneration;
          },
          get refs() {
            return harness.slotBindings.toolbarProps.refs;
          },
          get upstreamStatus() {
            return harness.slotBindings.toolbarProps.upstreamStatus;
          },
          get syncState() {
            return harness.slotBindings.toolbarProps.syncState;
          },
          get pullStrategy() {
            return harness.slotBindings.toolbarProps.pullStrategy;
          },
          get rejectedNonFastForward() {
            return harness.slotBindings.toolbarProps.rejectedNonFastForward;
          },
          get nonFastForwardDetail() {
            return harness.slotBindings.toolbarProps.nonFastForwardDetail;
          },
          get isBusy() {
            return harness.slotBindings.toolbarProps.isBusy;
          },
          get canFetch() {
            return harness.slotBindings.toolbarProps.canFetch;
          },
          get canPull() {
            return harness.slotBindings.toolbarProps.canPull;
          },
          get canPush() {
            return harness.slotBindings.toolbarProps.canPush;
          },
          get canNewBranch() {
            return harness.slotBindings.toolbarProps.canNewBranch;
          },
          get canCheckoutBranch() {
            return harness.slotBindings.toolbarProps.canCheckoutBranch;
          },
          get isModalOpen() {
            return harness.slotBindings.toolbarProps.isModalOpen;
          },
          get needsRecovery() {
            return harness.slotBindings.toolbarProps.needsRecovery;
          },
          get isWorkingCopyWriteBlocked() {
            return harness.slotBindings.toolbarProps.isWorkingCopyWriteBlocked;
          },
          get isSyncWriteBlocked() {
            return harness.slotBindings.toolbarProps.isSyncWriteBlocked;
          },
          enableM11cControls: true,
          deliveredWaves: APP_SHELL_DELIVERED_WAVES,
          deliveredActionIds: APP_SHELL_DELIVERED_ACTION_IDS,
          onRefreshRepo: harness.slotBindings.toolbarProps.onRefreshRepo,
          onFetchRepo: harness.slotBindings.toolbarProps.onFetchRepo,
          onPullRepo: harness.slotBindings.toolbarProps.onPullRepo,
          onPushRepo: harness.slotBindings.toolbarProps.onPushRepo,
          onSyncFetch: harness.slotBindings.toolbarProps.onSyncFetch,
          onSyncPull: harness.slotBindings.toolbarProps.onSyncPull,
          onSyncPush: harness.slotBindings.toolbarProps.onSyncPush,
          onRequestPullAfterNff:
            harness.slotBindings.toolbarProps.onRequestPullAfterNff,
          onDismissSyncError:
            harness.slotBindings.toolbarProps.onDismissSyncError,
          onControllerReady:
            harness.slotBindings.toolbarProps.onControllerReady,
        },
      });
      flushSync();

      const buildMenuMap = (): Map<string, boolean> => {
        const built = buildNativeMenuSyncPayload({
          actionIds: APP_SHELL_NATIVE_MENU_ACTION_IDS,
          snapshot: repoStore.snapshot,
          repoId: repoStore.activeRepoId,
          selectionEpoch: repoStore.selectionGeneration,
          windowLabel: 'main',
          focusScope: 'working_copy',
          isTextInputFocused: false,
          isBusy: harness.shellDerived.isAnyOperationBusy,
          allowMessageOnlyAmend: false,
          hasSelection: harness.shellDerived.selectedFileEntry !== null,
          hasStagedChanges: repoStore.hasStagedChanges,
          hasUnstagedChanges: true,
          hasActiveOperation: false,
          hasUpstream: harness.shellDerived.hasUpstream,
          activeView: 'working_copy',
          diffViewMode: 'unified',
          ignoreWhitespace: false,
          sidebarVisible: true,
          amendActive: false,
          canAmendCurrentRepo: true,
          amendBaselineLoading: false,
          canCommitNow: harness.shellDerived.canCommitNow,
          canAiGenerateNow: harness.shellDerived.canAiGenerateNow,
          canFetchNow: harness.shellDerived.canFetchNow,
          canPullNow: harness.shellDerived.canPullNow,
          canPushNow: harness.shellDerived.canPushNow,
          canNewBranchNow: harness.shellDerived.canNewBranchNow,
          canCheckoutBranchNow: harness.shellDerived.canCheckoutBranchNow,
          isModalOpen: harness.shellDerived.isModalOpen,
          needsRecovery: harness.shellDerived.activeRepoNeedsRecovery,
          isSyncWriteBlocked: harness.shellDerived.isSyncWriteBlocked,
          canStageNow: harness.shellDerived.canStageWorkingCopyNow,
          canUnstageNow: harness.shellDerived.canUnstageWorkingCopyNow,
          canContinueOperationNow: harness.shellDerived.canContinueOperationNow,
          canSkipOperationNow: harness.shellDerived.canSkipOperationNow,
          canAbortOperationNow: harness.shellDerived.canAbortOperationNow,
          canAmendToggleNow: harness.shellDerived.canAmendToggleNow,
          isCheckedFallback: () => false,
        });
        const parsed = JSON.parse(built.serialized) as {
          items: Array<{ id: string; enabled: boolean }>;
        };
        return new Map(parsed.items.map((item) => [item.id, item.enabled]));
      };

      const verifyBlockedSyncAndAvailableRefresh = async (
        expectedRefreshCountAfter: number,
      ): Promise<void> => {
        flushSync();
        // 1. 拒推提示中的「先 Pull 整合」按钮呈禁用状态，点击和直调 handleRequestPullAfterNff 均被阻断且保留原拒推提示
        const pullFirstBtn = host.findByTestId(
          toolbarRoot,
          'push-pull-first-btn',
        )!;
        expect(pullFirstBtn).not.toBeNull();
        expect(pullFirstBtn.disabled).toBe(true);
        expect(pullFirstBtn.getAttribute('aria-disabled')).toBe('true');

        host.dispatchEvent(pullFirstBtn, 'click');
        await harness.syncOps.handleRequestPullAfterNff();
        await harness.syncOps.runSyncPull({ strategy: 'merge' });
        await harness.syncOps.runSyncPush();
        await harness.syncOps.runSyncFetch();
        await flushMicrotasks();
        flushSync();

        expect(pullIpcCount).toBe(0);
        expect(pushIpcCount).toBe(0);
        expect(fetchIpcCount).toBe(0);
        expect(harness.shellDerived.activePushRejectedNff).toBe(true);
        expect(
          host.findByTestId(toolbarRoot, 'push-non-fast-forward-notice'),
        ).not.toBeNull();

        // 2. 工具栏 Fetch 按钮与原生菜单 Fetch 同步禁用，派发不会触达 repo_fetch
        const fetchBtn = host.findByTestId(toolbarRoot, 'sync-fetch-btn')!;
        expect(fetchBtn.disabled).toBe(true);

        const menuMap = buildMenuMap();
        expect(menuMap.get('remote.fetch')).toBe(false);
        expect(menuMap.get('remote.pull')).toBe(false);
        expect(menuMap.get('remote.push')).toBe(false);
        expect(menuMap.get('repo.refresh')).toBe(true);

        const toolbarCtrl = harness.ui.activeToolbarController!;
        expect(toolbarCtrl).not.toBeNull();
        const fetchDispatch = await toolbarCtrl.dispatch(
          'remote.fetch',
          'native_menu',
        );
        expect(fetchDispatch.executed).toBe(false);
        expect(fetchDispatch.reason).toBe('capability_disabled');
        expect(fetchIpcCount).toBe(0);

        // 3. 工具栏与控制器 Refresh 入口保持可用
        const refreshBtn = host.findByTestId(
          toolbarRoot,
          'toolbar-btn-refresh',
        )!;
        expect(refreshBtn.disabled).toBe(false);
        const refreshDispatch = await toolbarCtrl.dispatch(
          'repo.refresh',
          'toolbar_button',
        );
        expect(refreshDispatch.executed).toBe(true);
        expect(refreshCount).toBe(expectedRefreshCountAfter);
      };

      // 场景 A：工作副本恢复锁生效
      harness.repoOperationState.markRepoNeedsRecovery(
        repoId,
        '写后重扫失败，需先刷新核对',
        { scope: 'working_copy', generation: gen },
      );
      expect(harness.shellDerived.activeRepoNeedsRecovery).toBe(true);
      await verifyBlockedSyncAndAvailableRefresh(1);

      // 场景 B：解除恢复锁但 Hunk 丢弃确认模态打开（等待超过工具栏 80ms 短窗防重再验证 Refresh）
      harness.repoOperationState.clearRepoNeedsRecovery(repoId, {
        scope: 'working_copy',
        generation: gen,
        confirmedRefreshAttemptSeq:
          harness.repoOperationState.getRepoRefreshAttemptSeq(repoId, gen),
      });
      harness.slotBindings.diffViewerProps.onHunkModalOpenChange(true);
      expect(harness.shellDerived.activeRepoNeedsRecovery).toBe(false);
      expect(harness.shellDerived.isModalOpen).toBe(true);
      expect(harness.shellDerived.isSyncWriteBlocked).toBe(true);
      await new Promise((resolve) => setTimeout(resolve, 95));
      await verifyBlockedSyncAndAvailableRefresh(2);

      // 场景 C：关闭 Hunk 确认框后打开文件丢弃确认模态（fileDiscardDialogOpen=true），同样全链路阻断同步并保留 Refresh
      harness.slotBindings.diffViewerProps.onHunkModalOpenChange(false);
      harness.slotBindings.fileListProps.onDiscardModalOpenChange(true);
      expect(harness.shellDerived.isSyncWriteBlocked).toBe(true);
      await new Promise((resolve) => setTimeout(resolve, 95));
      await verifyBlockedSyncAndAvailableRefresh(3);

      // 场景 D：关闭文件丢弃确认模态后打开非工作副本确认弹窗 branch-op-dialog，sync-fetch-btn 与 executeSyncOperation('fetch') 绝不被误伤
      harness.slotBindings.fileListProps.onDiscardModalOpenChange(false);
      harness.ui.branchOpDialog = {
        kind: 'rename',
        repoId,
        generation: gen,
        entry: refsV4.localBranches[0],
        newName: 'main-renamed',
        touched: false,
        submitting: false,
        error: null,
      };
      flushSync();
      expect(harness.shellDerived.isModalOpen).toBe(true);
      expect(harness.shellDerived.isWorkingCopyWriteBlocked).toBe(true);
      expect(harness.shellDerived.isSyncWriteBlocked).toBe(false);
      expect(harness.shellDerived.canFetchNow).toBe(true);

      const fetchBtnWithBranchDialog = host.findByTestId(
        toolbarRoot,
        'sync-fetch-btn',
      )!;
      expect(fetchBtnWithBranchDialog.disabled).toBe(false);
      expect(buildMenuMap().get('remote.fetch')).toBe(true);

      host.dispatchEvent(fetchBtnWithBranchDialog, 'click');
      await flushMicrotasks(12);
      flushSync();
      expect(fetchIpcCount).toBe(1);

      // 清理 branch-op-dialog 后验证全部入口恢复正常（不再处于阻断态）
      harness.ui.branchOpDialog = null;
      flushSync();
      expect(harness.shellDerived.isWorkingCopyWriteBlocked).toBe(false);
      expect(harness.shellDerived.isSyncWriteBlocked).toBe(false);
      expect(
        host.findByTestId(toolbarRoot, 'push-pull-first-btn')?.disabled,
      ).toBe(false);
      expect(buildMenuMap().get('remote.fetch')).toBe(true);

      unmount(mountedToolbar);
    } finally {
      restoreGlobals();
    }
  });
});

function makeUpstreamRefTree(
  repoId: string,
  stateVersion: number,
  headOid = '1111111111111111111111111111111111111111',
): RefTreeSnapshot {
  return {
    repoId,
    stateVersion,
    headRef: 'refs/heads/main',
    headOid,
    dirty: true,
    lastFetchTimestampMs: 1_700_000_000_000,
    localBranches: [
      {
        kind: 'LocalBranch',
        fullName: 'refs/heads/main',
        shortName: 'main',
        targetOid: headOid,
        isHead: true,
        upstreamFullName: 'refs/remotes/origin/main',
        aheadBehind: {
          ahead: 1,
          behind: 1,
          diverged: true,
        },
        remoteName: null,
      },
    ],
    remoteBranches: [
      {
        kind: 'RemoteBranch',
        fullName: 'refs/remotes/origin/main',
        shortName: 'origin/main',
        targetOid: '2222222222222222222222222222222222222222',
        isHead: false,
        upstreamFullName: null,
        aheadBehind: null,
        remoteName: 'origin',
      },
    ],
    tags: [],
  };
}

function createShellStageEffects(
  harness: ReturnType<typeof createProductionShellTestHarness>,
) {
  return buildShellActionEffects({
    getDiffViewMode: () => harness.ui.diffViewMode,
    setDiffViewMode: () => {},
    getIgnoreWhitespace: () => harness.ui.ignoreWhitespace,
    setIgnoreWhitespace: () => {},
    getSidebarVisible: () => true,
    setSidebarVisible: () => {},
    getSettingsOpen: () => false,
    setSettingsOpen: () => {},
    getRepoIdentitySaving: () => false,
    getOpenQuicklyOpen: () => harness.ui.openQuicklyOpen,
    openOpenQuicklyPanel: () => {},
    closeOpenQuicklyPanel: () => {},
    getShellNotice: () => harness.ui.activeShellNotice,
    setShellNotice: (n) => harness.ui.setShellNotice(n),
    getSelectedFileEntry: () => harness.shellDerived.selectedFileEntry,
    getIsAnyOperationBusy: () => harness.shellDerived.isAnyOperationBusy,
    isModalOpen: () => harness.ui.isModalOpen(),
    isWorkingCopyWriteBlocked: () =>
      harness.shellDerived.isWorkingCopyWriteBlocked,
    getActivePullStrategy: () => 'merge',
    getStageablePaths,
    getUnstageablePaths,
    switchToWorkingCopyView: () => {},
    switchToHistoryView: () => {},
    switchToBookmarksView: () => {},
    handleToggleAmendAction: async () => {},
    handleCommitAction: async () => {},
    runStageOrUnstagePaths: async (kind, paths) => {
      await harness.repoWrite.runStageOrUnstagePaths(kind, paths);
    },
    runRepoOperationExit: async () => {},
    runSyncFetch: async () => {},
    runSyncPull: async () => {},
    runSyncPush: async () => {},
    openNewBranchDialog: () => {},
    openCheckoutBranchDialog: () => {},
    openCloneDialogFromAction: () => {},
    minimizeNativeWindow: async () => {},
    flushAndCloseNativeWindow: async () => {},
  });
}

describe('12B.3 第 5 轮 3 项 P1 与 1 项 P2 定点回归（R4-P1-01 .. R4-P1-03 / R4-P2-01）', () => {

  it('R4-P1-01：自动补偿重拉拒收建锁后，经工具栏手动 Refresh 再次返回同版本快照与错误 requestId 时保持主壳与组件恢复锁（Stage All 0 新增 IPC），再次手动 Refresh 返回合法新 Diff 后顺利解锁', async () => {
    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    try {
      const ClientDiffViewer = await compileClientSvelteComponent<
        Record<string, unknown>
      >('src/components/diff-viewer/DiffViewer.svelte', host.renderer);
      const ClientFileList = await compileClientSvelteComponent<
        Record<string, unknown>
      >('src/components/working-copy/FileList.svelte', host.renderer);
      const ClientToolbar = await compileClientSvelteComponent<
        Record<string, unknown>
      >('src/components/toolbar/Toolbar.svelte', host.renderer);

      const repoId = 'repo-r4-p1-01';
      const entry = makeFileEntry({
        repoPath: 'src/manual-drop.ts',
        indexStatus: 'Unmodified',
        worktreeStatus: 'Modified',
      });
      const snapV4 = makeSnapshot({
        repoId,
        stateVersion: 4,
        indexVersion: 3,
        files: [entry],
      });

      let applyHunkIpcCount = 0;
      let stagePathsIpcCount = 0;
      let diffFetchCount = 0;
      let refreshCount = 0;

      setIpcTransportAdapter({
        async invoke<T>(command: string): Promise<T> {
          if (command === IPC_COMMANDS.REPO_APPLY_HUNK) {
            applyHunkIpcCount += 1;
            throw {
              code: 'IoError',
              message: 'Hunk write succeeded but post-write rescan failed',
              retryable: true,
              details: {
                needsRecovery: true,
                writeSucceeded: true,
                rescanError: 'rescan timeout',
              },
              latestStateVersion: 4,
              latestIndexVersion: 3,
            } satisfies CommandError;
          }
          if (command === IPC_COMMANDS.REPO_STAGE_PATHS) {
            stagePathsIpcCount += 1;
            return makeSnapshot({
              ...snapV4,
              stateVersion: 5,
              indexVersion: 4,
              files: [
                makeFileEntry({
                  repoPath: 'src/manual-drop.ts',
                  indexStatus: 'Modified',
                  worktreeStatus: 'Unmodified',
                }),
              ],
            }) as T;
          }
          return snapV4 as T;
        },
      });

      const harness = createProductionShellTestHarness({
        invokeRefreshRepoSnapshot: async () => {
          refreshCount += 1;
          return snapV4;
        },
      });
      const gen = repoStore.selectRepo(repoId);
      repoStore.applySnapshot(snapV4, { generation: gen });
      harness.ui.selectedFilePath = 'src/manual-drop.ts';
      const actionEffects = createShellStageEffects(harness);

      const diffRoot = host.createHostRoot();
      const mountedDiff = mount(ClientDiffViewer, {
        target: diffRoot,
        renderer: host.renderer,
        props: {
          get target() {
            return harness.slotBindings.diffViewerProps.target;
          },
          get fileStatus() {
            return harness.slotBindings.diffViewerProps.fileStatus;
          },
          get selectionGeneration() {
            return harness.slotBindings.diffViewerProps.selectionGeneration;
          },
          get hunkRecoveryBlocked() {
            return harness.slotBindings.diffViewerProps.hunkRecoveryBlocked;
          },
          get hunkRecoveryReason() {
            return harness.slotBindings.diffViewerProps.hunkRecoveryReason;
          },
          get refreshSuccessGeneration() {
            return harness.slotBindings.diffViewerProps
              .refreshSuccessGeneration;
          },
          get refreshAttemptGeneration() {
            return harness.slotBindings.diffViewerProps
              .refreshAttemptGeneration;
          },
          enableHunkActions: true,
          // 第 1 次初始加载合法；第 2 次自动补偿拒收；第 3 次手动刷新再次拒收；第 4 次手动刷新合法恢复
          fetcher: async (req: DiffRequest) => {
            diffFetchCount += 1;
            const useWrongRequestId =
              diffFetchCount === 2 || diffFetchCount === 3;
            return makeTextDiff({
              repoId: req.repoId,
              repoPath: req.repoPath,
              basis: req.basis,
              stateVersion: req.stateVersion,
              indexVersion: req.indexVersion,
              requestId: useWrongRequestId
                ? `req-mismatched-${diffFetchCount}`
                : (req.requestId ?? `req-valid-${diffFetchCount}`),
              sourceFingerprint: 'sha256:fp-r4-p1-01-v4',
            });
          },
          onApplyHunk: harness.slotBindings.diffViewerProps.onApplyHunk,
          onRefreshAfterHunk:
            harness.slotBindings.diffViewerProps.onRefreshAfterHunk,
          onHunkFeedback: harness.slotBindings.diffViewerProps.onHunkFeedback,
          onRecoveryBlockChange:
            harness.slotBindings.diffViewerProps.onRecoveryBlockChange,
        },
      });

      const fileRoot = host.createHostRoot();
      const mountedFiles = mount(ClientFileList, {
        target: fileRoot,
        renderer: host.renderer,
        props: {
          get repoId() {
            return harness.slotBindings.fileListProps.repoId;
          },
          get selectionGeneration() {
            return harness.slotBindings.fileListProps.selectionGeneration;
          },
          get files() {
            return harness.slotBindings.fileListProps.files;
          },
          get allowedActions() {
            return harness.slotBindings.fileListProps.allowedActions;
          },
          get isBusy() {
            return harness.slotBindings.fileListProps.isBusy;
          },
          get needsRecovery() {
            return harness.slotBindings.fileListProps.needsRecovery;
          },
          get recoveryReason() {
            return harness.slotBindings.fileListProps.recoveryReason;
          },
          get refreshSuccessGeneration() {
            return harness.slotBindings.fileListProps.refreshSuccessGeneration;
          },
          get stateVersion() {
            return harness.slotBindings.fileListProps.stateVersion;
          },
          get indexVersion() {
            return harness.slotBindings.fileListProps.indexVersion;
          },
          onStagePaths: harness.slotBindings.fileListProps.onStagePaths,
          onStageAll: harness.slotBindings.fileListProps.onStageAll,
          onRequestRefresh: harness.slotBindings.fileListProps.onRequestRefresh,
          onRecoveryBlockChange:
            harness.slotBindings.fileListProps.onRecoveryBlockChange,
        },
      });

      const toolbarRoot = host.createHostRoot();
      const mountedToolbar = mount(ClientToolbar, {
        target: toolbarRoot,
        renderer: host.renderer,
        props: {
          bindNativeMenu: false,
          get snapshot() {
            return harness.slotBindings.toolbarProps.snapshot;
          },
          get selectionEpoch() {
            return harness.slotBindings.toolbarProps.selectionEpoch;
          },
          get repoGeneration() {
            return harness.slotBindings.toolbarProps.repoGeneration;
          },
          get isBusy() {
            return harness.slotBindings.toolbarProps.isBusy;
          },
          get needsRecovery() {
            return harness.slotBindings.toolbarProps.needsRecovery;
          },
          get isWorkingCopyWriteBlocked() {
            return harness.slotBindings.toolbarProps.isWorkingCopyWriteBlocked;
          },
          get isSyncWriteBlocked() {
            return harness.slotBindings.toolbarProps.isSyncWriteBlocked;
          },
          deliveredWaves: APP_SHELL_DELIVERED_WAVES,
          deliveredActionIds: APP_SHELL_DELIVERED_ACTION_IDS,
          onRefreshRepo: harness.slotBindings.toolbarProps.onRefreshRepo,
          onSnapshotUpdated:
            harness.slotBindings.toolbarProps.onSnapshotUpdated,
          onControllerReady:
            harness.slotBindings.toolbarProps.onControllerReady,
        },
      });

      await flushMicrotasks(12);
      flushSync();
      expect(diffFetchCount).toBe(1);
      expect(harness.shellDerived.activeRepoNeedsRecovery).toBe(false);
      expect(harness.shellDerived.canStageWorkingCopyNow).toBe(true);

      // 1. 点击 Stage Hunk -> needsRecovery: true -> 自动补偿接纳 v4 快照，但第 2 次 Diff 因 requestId 不匹配被拒收，建立恢复锁
      host.dispatchEvent(
        host.findByTestId(diffRoot, 'hunk-action-stage-0')!,
        'click',
      );
      await flushMicrotasks(24);
      flushSync();

      expect(applyHunkIpcCount).toBe(1);
      expect(diffFetchCount).toBe(2);
      expect(harness.shellDerived.activeRepoNeedsRecovery).toBe(true);
      expect(harness.shellDerived.canStageWorkingCopyNow).toBe(false);

      // 2. 经工具栏手动 Refresh 再次返回同版本 v4 快照，但第 3 次重拉 Diff 再次返回错误 requestId 被拒收
      const toolbarCtrl = harness.ui.activeToolbarController!;
      const manualRefresh1 = await toolbarCtrl.dispatch(
        'repo.refresh',
        'toolbar_button',
      );
      expect(manualRefresh1.executed).toBe(true);
      await flushMicrotasks(24);
      flushSync();

      expect(refreshCount).toBe(2);
      expect(diffFetchCount).toBe(3);
      // 核心断言：主壳与组件恢复锁依然严格维持，Stage All 零新增 IPC
      expect(harness.shellDerived.activeRepoNeedsRecovery).toBe(true);
      expect(
        harness.repoOperationState.isRepoNeedsRecovery(repoId, gen),
      ).toBe(true);
      expect(harness.shellDerived.canStageWorkingCopyNow).toBe(false);
      expect(
        host
          .findByTestId(diffRoot, 'hunk-action-stage-0')
          ?.getAttribute('aria-disabled'),
      ).toBe('true');
      expect(
        host
          .findByTestId(fileRoot, 'file-list-stage-all')
          ?.getAttribute('disabled'),
      ).not.toBeNull();
      const rejectFeedback = host.findByTestId(diffRoot, 'diff-hunk-feedback')!;
      expect(rejectFeedback.getAttribute('data-needs-recovery')).toBe('true');
      expect(readNodeText(rejectFeedback)).toContain('request_id_mismatch');

      // 主壳 Stage All 与 FileList Stage All 触发均严格 0 新增 IPC
      await actionEffects.onStageAll();
      host.dispatchEvent(
        host.findByTestId(fileRoot, 'file-list-stage-all')!,
        'click',
      );
      await flushMicrotasks(8);
      expect(stagePathsIpcCount).toBe(0);

      // 3. 等待超过工具栏 80ms 短窗防重后，再次经工具栏手动 Refresh 返回同版本 v4 与合法新 Diff -> 顺利恢复解锁
      await new Promise((resolve) => setTimeout(resolve, 95));
      const manualRefresh2 = await toolbarCtrl.dispatch(
        'repo.refresh',
        'toolbar_button',
      );
      expect(manualRefresh2.executed).toBe(true);
      await flushMicrotasks(24);
      flushSync();

      expect(refreshCount).toBe(3);
      expect(diffFetchCount).toBe(4);
      expect(harness.shellDerived.activeRepoNeedsRecovery).toBe(false);
      expect(
        harness.repoOperationState.isRepoNeedsRecovery(repoId, gen),
      ).toBe(false);
      expect(harness.shellDerived.canStageWorkingCopyNow).toBe(true);
      expect(
        host
          .findByTestId(diffRoot, 'hunk-action-stage-0')
          ?.getAttribute('aria-disabled'),
      ).toBeNull();
      expect(
        host
          .findByTestId(fileRoot, 'file-list-stage-all')
          ?.getAttribute('disabled'),
      ).toBeNull();

      // 解锁后主壳 Stage All 可正常发出 IPC
      await actionEffects.onStageAll();
      await flushMicrotasks(8);
      expect(stagePathsIpcCount).toBe(1);

      unmount(mountedToolbar);
      unmount(mountedFiles);
      unmount(mountedDiff);
    } finally {
      restoreGlobals();
    }
  });

  it('R4-P1-02 路径 A：建锁前发起的手动刷新与普通重扫迟到返回更高版本 v5 绝不解除新建立的恢复锁（Stage 仍被阻断且累计 IPC 仍为 1）', async () => {
    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    try {
      const ClientFileList = await compileClientSvelteComponent<
        Record<string, unknown>
      >('src/components/working-copy/FileList.svelte', host.renderer);

      const runPreLockV5Race = async (
        mode: 'manual_refresh' | 'rescan',
      ): Promise<void> => {
        const repoId = `repo-r4-p1-02-a-${mode}`;
        const entry = makeFileEntry({
          repoPath: 'src/path-a.ts',
          indexStatus: 'Unmodified',
          worktreeStatus: 'Modified',
        });
        const snapV4 = makeSnapshot({
          repoId,
          stateVersion: 4,
          indexVersion: 3,
          files: [entry],
        });
        const snapV5 = makeSnapshot({
          repoId,
          stateVersion: 5,
          indexVersion: 3,
          files: [entry],
        });

        const preLockDeferred = createDeferred<RepoSnapshot>();
        let refreshCallSeq = 0;
        let stageIpcCount = 0;

        setIpcTransportAdapter({
          async invoke<T>(command: string): Promise<T> {
            if (command === IPC_COMMANDS.REPO_STAGE_PATHS) {
              stageIpcCount += 1;
              throw {
                code: 'IoError',
                message: 'Stage succeeded but post-write rescan failed',
                retryable: true,
                details: {
                  needsRecovery: true,
                  writeSucceeded: true,
                  rescanError: 'rescan failed',
                },
                latestStateVersion: 4,
                latestIndexVersion: 3,
              } satisfies CommandError;
            }
            return snapV5 as T;
          },
        });

        const harness = createProductionShellTestHarness({
          invokeRefreshRepoSnapshot: async () => {
            refreshCallSeq += 1;
            if (refreshCallSeq === 1) {
              return await preLockDeferred.promise;
            }
            if (refreshCallSeq === 2) {
              // 自动补偿刷新失败以维持恢复锁
              throw {
                code: 'IoError',
                message: '自动补偿刷新失败',
                retryable: true,
                details: null,
              } satisfies CommandError;
            }
            return snapV5;
          },
        });
        const gen = repoStore.selectRepo(repoId);
        repoStore.applySnapshot(snapV4, { generation: gen });
        const actionEffects = createShellStageEffects(harness);

        const root = host.createHostRoot();
        const mounted = mount(ClientFileList, {
          target: root,
          renderer: host.renderer,
          props: {
            get repoId() {
              return harness.slotBindings.fileListProps.repoId;
            },
            get selectionGeneration() {
              return harness.slotBindings.fileListProps.selectionGeneration;
            },
            get files() {
              return harness.slotBindings.fileListProps.files;
            },
            get allowedActions() {
              return harness.slotBindings.fileListProps.allowedActions;
            },
            get isBusy() {
              return harness.slotBindings.fileListProps.isBusy;
            },
            get needsRecovery() {
              return harness.slotBindings.fileListProps.needsRecovery;
            },
            get recoveryReason() {
              return harness.slotBindings.fileListProps.recoveryReason;
            },
            get refreshSuccessGeneration() {
              return harness.slotBindings.fileListProps
                .refreshSuccessGeneration;
            },
            get stateVersion() {
              return harness.slotBindings.fileListProps.stateVersion;
            },
            get indexVersion() {
              return harness.slotBindings.fileListProps.indexVersion;
            },
            onStagePaths: harness.slotBindings.fileListProps.onStagePaths,
            onStageAll: harness.slotBindings.fileListProps.onStageAll,
            onRequestRefresh:
              harness.slotBindings.fileListProps.onRequestRefresh,
            onRecoveryBlockChange:
              harness.slotBindings.fileListProps.onRecoveryBlockChange,
          },
        });
        flushSync();

        // 1. 建锁前先发起手动刷新或普通重扫并挂起
        const preLockPromise =
          mode === 'manual_refresh'
            ? harness.repoSnapshot.handleRefreshRepo(repoId)
            : harness.repoSnapshot.rescanRepoSnapshotWithStatus(repoId);

        // 2. 触发 Stage 失败（needsRecovery: true）且补偿刷新失败 -> 建立 working_copy 恢复锁
        const row = host.findByTestId(root, 'file-list-file-row')!;
        host.dispatchEvent(row, 'contextmenu', { clientX: 20, clientY: 30 });
        flushSync();
        host.dispatchEvent(
          host.findByTestId(root, 'file-menu-action-stage')!,
          'click',
        );
        await flushMicrotasks(16);
        flushSync();

        expect(stageIpcCount).toBe(1);
        expect(harness.shellDerived.activeRepoNeedsRecovery).toBe(true);
        expect(harness.shellDerived.canStageWorkingCopyNow).toBe(false);

        // 3. 释放建锁前的旧请求，返回更高版本 v5
        preLockDeferred.resolve(snapV5);
        if (mode === 'manual_refresh') {
          const lateSnap = (await preLockPromise) as RepoSnapshot | undefined;
          expect(lateSnap?.stateVersion).toBe(5);
          harness.repoSnapshot.handleIncomingSnapshot(lateSnap!);
        } else {
          const lateRes = await preLockPromise;
          expect((lateRes as { snapshot: RepoSnapshot }).snapshot.stateVersion).toBe(
            5,
          );
        }
        await flushMicrotasks(12);
        flushSync();

        // 核心断言：即使 repoStore 已接纳 v5（acceptedSnapshotSeq 推进），后建立的恢复锁必须仍有效且有效恢复刷新计数保持 0
        expect(repoStore.stateVersion).toBe(5);
        expect(repoStore.acceptedSnapshotSeq).toBeGreaterThanOrEqual(2);
        expect(harness.shellDerived.activeRepoRefreshSuccessSeq).toBe(0);
        expect(
          harness.repoOperationState.isRepoNeedsRecovery(repoId, gen),
        ).toBe(true);
        expect(harness.shellDerived.activeRepoNeedsRecovery).toBe(true);
        expect(harness.shellDerived.canStageWorkingCopyNow).toBe(false);
        expect(
          host
            .findByTestId(root, 'file-list-stage-all')
            ?.getAttribute('disabled'),
        ).not.toBeNull();

        // 经主壳动作、最终写入口与界面按钮触发 Stage 全部被阻断，累计 IPC 仍为 1
        await actionEffects.onStageAll();
        await expect(
          harness.repoWrite.runStageOrUnstagePaths('stage', ['src/path-a.ts']),
        ).rejects.toMatchObject({
          code: 'StaleState',
          details: { needsRecovery: true, blockedByRecoveryLock: true },
        });
        host.dispatchEvent(
          host.findByTestId(root, 'file-list-stage-all')!,
          'click',
        );
        await flushMicrotasks(8);
        expect(stageIpcCount).toBe(1);

        // 4. 建锁之后再发起一次合法手动刷新返回同版本 v5 -> 顺利解锁
        const freshAfterLock = await harness.repoSnapshot.handleRefreshRepo(
          repoId,
        );
        harness.repoSnapshot.handleIncomingSnapshot(freshAfterLock!);
        await flushMicrotasks(12);
        flushSync();
        expect(harness.shellDerived.activeRepoNeedsRecovery).toBe(false);
        expect(harness.shellDerived.activeRepoRefreshSuccessSeq).toBe(1);

        unmount(mounted);
      };

      await runPreLockV5Race('manual_refresh');
      await runPreLockV5Race('rescan');
    } finally {
      restoreGlobals();
    }
  });

  it('R4-P1-02 路径 B：Hunk 补偿等待 Diff 期间发生 Stage 失败新建锁，释放旧 Hunk 迟到合法 Diff 后新锁仍有效且主壳 Stage All 仍被阻断（累计 IPC 仍为 1）', async () => {
    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    try {
      const ClientDiffViewer = await compileClientSvelteComponent<
        Record<string, unknown>
      >('src/components/diff-viewer/DiffViewer.svelte', host.renderer);

      // 子场景 1：Hunk 返回 needsRecovery 建锁 lockSeq=old 并在补偿 Diff 等待期间，主壳新建 Stage 失败锁 lockSeq=new；
      // 释放旧 Hunk 迟到合法 Diff 后，clearLocalRecoveryBlock 携带旧 lockSeq 不得清除新锁
      {
        const repoId = 'repo-r4-p1-02-b-needs-recovery';
        const entry = makeFileEntry({
          repoPath: 'src/path-b1.ts',
          indexStatus: 'Unmodified',
          worktreeStatus: 'Modified',
        });
        const snapV4 = makeSnapshot({
          repoId,
          stateVersion: 4,
          indexVersion: 3,
          files: [entry],
        });

        let fetchCount = 0;
        let stageIpcCount = 0;
        const lateDiffDeferred = createDeferred<DiffResponse>();
        let lateDiffRequestId = '';

        setIpcTransportAdapter({
          async invoke<T>(command: string): Promise<T> {
            if (command === IPC_COMMANDS.REPO_APPLY_HUNK) {
              throw {
                code: 'IoError',
                message: 'Hunk post-write rescan failed',
                retryable: true,
                details: {
                  needsRecovery: true,
                  writeSucceeded: true,
                  rescanError: 'hunk rescan failed',
                },
                latestStateVersion: 4,
                latestIndexVersion: 3,
              } satisfies CommandError;
            }
            if (command === IPC_COMMANDS.REPO_STAGE_PATHS) {
              stageIpcCount += 1;
              return snapV4 as T;
            }
            return snapV4 as T;
          },
        });

        const harness = createProductionShellTestHarness({
          invokeRefreshRepoSnapshot: async () => snapV4,
        });
        const gen = repoStore.selectRepo(repoId);
        repoStore.applySnapshot(snapV4, { generation: gen });
        harness.ui.selectedFilePath = 'src/path-b1.ts';
        const actionEffects = createShellStageEffects(harness);

        const diffRoot = host.createHostRoot();
        const mountedDiff = mount(ClientDiffViewer, {
          target: diffRoot,
          renderer: host.renderer,
          props: {
            get target() {
              return harness.slotBindings.diffViewerProps.target;
            },
            get fileStatus() {
              return harness.slotBindings.diffViewerProps.fileStatus;
            },
            get selectionGeneration() {
              return harness.slotBindings.diffViewerProps.selectionGeneration;
            },
            get hunkRecoveryBlocked() {
              return harness.slotBindings.diffViewerProps.hunkRecoveryBlocked;
            },
            get hunkRecoveryReason() {
              return harness.slotBindings.diffViewerProps.hunkRecoveryReason;
            },
            get refreshSuccessGeneration() {
              return harness.slotBindings.diffViewerProps
                .refreshSuccessGeneration;
            },
            get refreshAttemptGeneration() {
              return harness.slotBindings.diffViewerProps
                .refreshAttemptGeneration;
            },
            enableHunkActions: true,
            fetcher: async (req: DiffRequest) => {
              fetchCount += 1;
              if (fetchCount === 1) {
                return makeTextDiff({
                  repoId: req.repoId,
                  repoPath: req.repoPath,
                  basis: req.basis,
                  stateVersion: req.stateVersion,
                  indexVersion: req.indexVersion,
                  requestId: req.requestId ?? 'req-b1-initial',
                  sourceFingerprint: 'sha256:fp-b1-v4',
                });
              }
              lateDiffRequestId = req.requestId ?? 'req-b1-late';
              return await lateDiffDeferred.promise;
            },
            onApplyHunk: harness.slotBindings.diffViewerProps.onApplyHunk,
            onRefreshAfterHunk:
              harness.slotBindings.diffViewerProps.onRefreshAfterHunk,
            onHunkFeedback: harness.slotBindings.diffViewerProps.onHunkFeedback,
            onRecoveryBlockChange:
              harness.slotBindings.diffViewerProps.onRecoveryBlockChange,
          },
        });
        await flushMicrotasks(10);
        flushSync();

        // 1. 触发 Hunk needsRecovery -> DiffViewer 建立带专属 lockSeq 的锁，并挂起在补偿 Diff 重拉
        host.dispatchEvent(
          host.findByTestId(diffRoot, 'hunk-action-stage-0')!,
          'click',
        );
        await flushMicrotasks(16);
        flushSync();
        expect(fetchCount).toBe(2);
        const oldLockSeq =
          harness.repoOperationState.getWorkingCopyRecoveryLockSeq(repoId, gen);
        expect(oldLockSeq).toBeGreaterThan(0);

        // 2. 等待旧 Hunk Diff 期间，模拟后续 Stage 失败在主壳新建更高代次的恢复锁
        const newerStageLockSeq =
          harness.repoOperationState.markRepoNeedsRecovery(
            repoId,
            '后续 Stage 写后重扫失败，新建恢复锁',
            { scope: 'working_copy', generation: gen },
          );
        expect(newerStageLockSeq).toBeGreaterThan(oldLockSeq);

        // 3. 释放旧 Hunk 迟到的合法 Diff -> clearLocalRecoveryBlock 携带旧 lockSeq 不得清除后续 Stage 新锁
        lateDiffDeferred.resolve(
          makeTextDiff({
            repoId,
            repoPath: 'src/path-b1.ts',
            basis: 'Unstaged',
            stateVersion: 4,
            indexVersion: 3,
            requestId: lateDiffRequestId,
            sourceFingerprint: 'sha256:fp-b1-v4',
          }),
        );
        await flushMicrotasks(24);
        flushSync();

        expect(
          harness.repoOperationState.getWorkingCopyRecoveryLockSeq(repoId, gen),
        ).toBe(newerStageLockSeq);
        expect(harness.shellDerived.activeRepoNeedsRecovery).toBe(true);
        expect(harness.shellDerived.canStageWorkingCopyNow).toBe(false);

        await actionEffects.onStageAll();
        expect(stageIpcCount).toBe(0);

        unmount(mountedDiff);
      }

      // 子场景 2：Hunk 返回 StaleState 进入补偿 Diff 等待期间，真实 Stage 失败发出 1 次 IPC 并新建恢复锁；
      // 释放旧 Hunk 迟到合法 Diff 后，新锁仍有效且主壳 Stage All 仍被阻断（累计 Stage IPC 仍为 1）
      {
        const repoId = 'repo-r4-p1-02-b-stale-then-stage';
        const entry = makeFileEntry({
          repoPath: 'src/path-b2.ts',
          indexStatus: 'Unmodified',
          worktreeStatus: 'Modified',
        });
        const snapV4 = makeSnapshot({
          repoId,
          stateVersion: 4,
          indexVersion: 3,
          files: [entry],
        });

        let fetchCount = 0;
        let refreshSeq = 0;
        let stageIpcCount = 0;
        const lateDiffDeferred = createDeferred<DiffResponse>();
        let lateDiffRequestId = '';

        setIpcTransportAdapter({
          async invoke<T>(command: string): Promise<T> {
            if (command === IPC_COMMANDS.REPO_APPLY_HUNK) {
              throw {
                code: 'StaleState',
                message: 'Hunk stale fingerprint',
                retryable: true,
                details: null,
                latestStateVersion: 4,
                latestIndexVersion: 3,
              } satisfies CommandError;
            }
            if (command === IPC_COMMANDS.REPO_STAGE_PATHS) {
              stageIpcCount += 1;
              throw {
                code: 'IoError',
                message: 'Stage succeeded but post-write rescan failed',
                retryable: true,
                details: {
                  needsRecovery: true,
                  writeSucceeded: true,
                  rescanError: 'stage rescan failed',
                },
                latestStateVersion: 4,
                latestIndexVersion: 3,
              } satisfies CommandError;
            }
            return snapV4 as T;
          },
        });

        const harness = createProductionShellTestHarness({
          invokeRefreshRepoSnapshot: async () => {
            refreshSeq += 1;
            // 第 1 次给 Hunk StaleState 补偿刷新返回 v4；第 2 次给 Stage 失败补偿刷新抛错以维持新锁
            if (refreshSeq === 1) {
              return snapV4;
            }
            throw {
              code: 'IoError',
              message: 'Stage 自动补偿刷新失败',
              retryable: true,
              details: null,
            } satisfies CommandError;
          },
        });
        const gen = repoStore.selectRepo(repoId);
        repoStore.applySnapshot(snapV4, { generation: gen });
        harness.ui.selectedFilePath = 'src/path-b2.ts';
        const actionEffects = createShellStageEffects(harness);

        const diffRoot = host.createHostRoot();
        const mountedDiff = mount(ClientDiffViewer, {
          target: diffRoot,
          renderer: host.renderer,
          props: {
            get target() {
              return harness.slotBindings.diffViewerProps.target;
            },
            get fileStatus() {
              return harness.slotBindings.diffViewerProps.fileStatus;
            },
            get selectionGeneration() {
              return harness.slotBindings.diffViewerProps.selectionGeneration;
            },
            get hunkRecoveryBlocked() {
              return harness.slotBindings.diffViewerProps.hunkRecoveryBlocked;
            },
            get hunkRecoveryReason() {
              return harness.slotBindings.diffViewerProps.hunkRecoveryReason;
            },
            get refreshSuccessGeneration() {
              return harness.slotBindings.diffViewerProps
                .refreshSuccessGeneration;
            },
            get refreshAttemptGeneration() {
              return harness.slotBindings.diffViewerProps
                .refreshAttemptGeneration;
            },
            enableHunkActions: true,
            fetcher: async (req: DiffRequest) => {
              fetchCount += 1;
              if (fetchCount === 1) {
                return makeTextDiff({
                  repoId: req.repoId,
                  repoPath: req.repoPath,
                  basis: req.basis,
                  stateVersion: req.stateVersion,
                  indexVersion: req.indexVersion,
                  requestId: req.requestId ?? 'req-b2-initial',
                  sourceFingerprint: 'sha256:fp-b2-v4',
                });
              }
              lateDiffRequestId = req.requestId ?? 'req-b2-late';
              return await lateDiffDeferred.promise;
            },
            onApplyHunk: harness.slotBindings.diffViewerProps.onApplyHunk,
            onRefreshAfterHunk:
              harness.slotBindings.diffViewerProps.onRefreshAfterHunk,
            onHunkFeedback: harness.slotBindings.diffViewerProps.onHunkFeedback,
            onRecoveryBlockChange:
              harness.slotBindings.diffViewerProps.onRecoveryBlockChange,
          },
        });
        await flushMicrotasks(10);
        flushSync();

        // 1. 触发 Hunk StaleState -> 补偿刷新接纳 v4 后挂起在 Diff 重拉
        host.dispatchEvent(
          host.findByTestId(diffRoot, 'hunk-action-stage-0')!,
          'click',
        );
        await flushMicrotasks(16);
        flushSync();
        expect(fetchCount).toBe(2);

        // 2. 等待旧 Hunk Diff 期间，真实触发一次 Stage 失败（累计 IPC = 1）并建立新工作副本恢复锁
        await expect(
          harness.repoWrite.runStageOrUnstagePaths('stage', ['src/path-b2.ts']),
        ).rejects.toMatchObject({
          code: 'IoError',
        });
        await flushMicrotasks(12);
        flushSync();

        expect(stageIpcCount).toBe(1);
        expect(harness.shellDerived.activeRepoNeedsRecovery).toBe(true);
        expect(harness.shellDerived.canStageWorkingCopyNow).toBe(false);

        // 3. 释放旧 Hunk 迟到的合法 Diff -> 绝不能清除 Stage 新建的恢复锁，主壳 Stage All 仍被阻断且累计 IPC 仍为 1
        lateDiffDeferred.resolve(
          makeTextDiff({
            repoId,
            repoPath: 'src/path-b2.ts',
            basis: 'Unstaged',
            stateVersion: 4,
            indexVersion: 3,
            requestId: lateDiffRequestId,
            sourceFingerprint: 'sha256:fp-b2-v4',
          }),
        );
        await flushMicrotasks(24);
        flushSync();

        expect(harness.shellDerived.activeRepoNeedsRecovery).toBe(true);
        expect(
          harness.repoOperationState.isRepoNeedsRecovery(repoId, gen),
        ).toBe(true);
        expect(harness.shellDerived.canStageWorkingCopyNow).toBe(false);

        await actionEffects.onStageAll();
        await expect(
          harness.repoWrite.runStageOrUnstagePaths('stage', ['src/path-b2.ts']),
        ).rejects.toMatchObject({
          code: 'StaleState',
          details: { needsRecovery: true, blockedByRecoveryLock: true },
        });
        expect(stageIpcCount).toBe(1);

        unmount(mountedDiff);
      }
    } finally {
      restoreGlobals();
    }
  });

  it('R4-P1-02 路径 C：建锁前发起的 Fetch 迟到返回合法 v4/i3（或升版 v5/i3）事务快照与引用树，绝不解除后建立的恢复锁且主壳 Stage All 仍为 0 新增 IPC', async () => {
    for (const responseVersion of [4, 5] as const) {
      const repoId = `repo-r4-p1-02-c-v${responseVersion}`;
      const entry = makeFileEntry({
        repoPath: 'src/path-c.ts',
        indexStatus: 'Unmodified',
        worktreeStatus: 'Modified',
      });
      const snapV4 = makeSnapshot({
        repoId,
        stateVersion: 4,
        indexVersion: 3,
        files: [entry],
      });
      const fetchSnap = makeSnapshot({
        repoId,
        stateVersion: responseVersion,
        indexVersion: 3,
        files: [entry],
      });
      const refsResp = makeUpstreamRefTree(
        repoId,
        responseVersion,
        fetchSnap.headOid ?? undefined,
      );

      const fetchDeferred = createDeferred<SyncOperationResponse>();
      let stageIpcCount = 0;

      setIpcTransportAdapter({
        async invoke<T>(command: string): Promise<T> {
          if (command === IPC_COMMANDS.REPO_FETCH) {
            return (await fetchDeferred.promise) as T;
          }
          if (command === IPC_COMMANDS.REPO_STAGE_PATHS) {
            stageIpcCount += 1;
            return snapV4 as T;
          }
          return snapV4 as T;
        },
      });

      const harness = createProductionShellTestHarness({
        useRealRefsLoader: true,
        useRealSyncOperations: true,
        invokeRefreshRepoSnapshot: async () => fetchSnap,
      });
      const gen = repoStore.selectRepo(repoId);
      repoStore.applySnapshot(snapV4, { generation: gen });
      harness.ui.repoRefs = makeUpstreamRefTree(
        repoId,
        4,
        snapV4.headOid ?? undefined,
      );
      const actionEffects = createShellStageEffects(harness);

      // 1. 建锁前先发起 Fetch（initiatedLockSeq = 0）并挂起等待后端响应
      const pendingFetch = harness.syncOps.runSyncFetch();
      await flushMicrotasks(8);

      // 2. Fetch 在途期间建立工作副本恢复锁（lockSeq >= 1）
      const createdLockSeq = harness.repoOperationState.markRepoNeedsRecovery(
        repoId,
        'Fetch 在途期间工作副本写后重扫失败，新建恢复锁',
        { scope: 'working_copy', generation: gen },
      );
      expect(createdLockSeq).toBeGreaterThan(0);
      expect(harness.shellDerived.activeRepoNeedsRecovery).toBe(true);

      // 3. 释放建锁前发起的 Fetch，返回合法事务快照（v4/i3 或 v5/i3）与引用树
      fetchDeferred.resolve({
        operationId: `op-fetch-path-c-v${responseVersion}`,
        snapshot: fetchSnap,
        refs: refsResp,
        rejectedNonFastForward: false,
        hasConflicts: false,
        diagnosticOutput: '',
      });
      await pendingFetch;
      await flushMicrotasks(12);

      // 核心断言：后建立的恢复锁必须仍有效、刷新成功计数仍为 0、主壳 Stage All 仍被阻断且 0 新增 IPC
      expect(
        harness.repoOperationState.isRepoNeedsRecovery(repoId, gen),
      ).toBe(true);
      expect(harness.shellDerived.activeRepoNeedsRecovery).toBe(true);
      expect(harness.shellDerived.canStageWorkingCopyNow).toBe(false);
      expect(harness.shellDerived.activeRepoRefreshSuccessSeq).toBe(0);

      await actionEffects.onStageAll();
      await expect(
        harness.repoWrite.runStageOrUnstagePaths('stage', ['src/path-c.ts']),
      ).rejects.toMatchObject({
        code: 'StaleState',
        details: { needsRecovery: true, blockedByRecoveryLock: true },
      });
      expect(stageIpcCount).toBe(0);
    }
  });

  it('R4-P1-03：同步通道初始化挂起期间打开 FileDiscardDialog / HunkDiscardDialog 或建立恢复锁，释放通道后「先 Pull 整合」、Fetch、Push 均 0 IPC、原拒推提示保留且忙碌态干净回收，同时不误伤 branch-op-dialog 下的 Fetch', async () => {
    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    try {
      const ClientFileList = await compileClientSvelteComponent<
        Record<string, unknown>
      >('src/components/working-copy/FileList.svelte', host.renderer);
      const ClientDiffViewer = await compileClientSvelteComponent<
        Record<string, unknown>
      >('src/components/diff-viewer/DiffViewer.svelte', host.renderer);
      const ClientToolbar = await compileClientSvelteComponent<
        Record<string, unknown>
      >('src/components/toolbar/Toolbar.svelte', host.renderer);

      const repoId = 'repo-r4-p1-03';
      const entry = makeFileEntry({
        repoPath: 'src/sync-channel-race.ts',
        indexStatus: 'Unmodified',
        worktreeStatus: 'Modified',
      });
      const snapV4 = makeSnapshot({
        repoId,
        stateVersion: 4,
        indexVersion: 3,
        files: [entry],
      });
      const refsV4 = makeUpstreamRefTree(
        repoId,
        4,
        snapV4.headOid ?? undefined,
      );

      let pullIpcCount = 0;
      let fetchIpcCount = 0;
      let pushIpcCount = 0;
      const prepareDeferred = createDeferred<PrepareDiscardFilesResponse>();
      let channelGate: ReturnType<typeof createDeferred<void>> | null = null;
      let closedChannelCount = 0;

      setIpcTransportAdapter({
        async invoke<T>(command: string): Promise<T> {
          if (command === IPC_COMMANDS.REPO_PREPARE_DISCARD_FILES) {
            return (await prepareDeferred.promise) as T;
          }
          if (command === IPC_COMMANDS.REPO_PULL) {
            pullIpcCount += 1;
            return {
              operationId: 'op-pull-r4-p1-03',
              snapshot: snapV4,
              refs: refsV4,
              rejectedNonFastForward: false,
              hasConflicts: false,
              diagnosticOutput: '',
            } satisfies SyncOperationResponse as T;
          }
          if (command === IPC_COMMANDS.REPO_FETCH) {
            fetchIpcCount += 1;
            return {
              operationId: 'op-fetch-r4-p1-03',
              snapshot: snapV4,
              refs: refsV4,
              rejectedNonFastForward: false,
              hasConflicts: false,
              diagnosticOutput: '',
            } satisfies SyncOperationResponse as T;
          }
          if (command === IPC_COMMANDS.REPO_PUSH) {
            pushIpcCount += 1;
            return {
              operationId: 'op-push-r4-p1-03',
              snapshot: snapV4,
              refs: refsV4,
              rejectedNonFastForward: false,
              hasConflicts: false,
              diagnosticOutput: '',
            } satisfies SyncOperationResponse as T;
          }
          return snapV4 as T;
        },
      });

      const harness = createProductionShellTestHarness({
        useRealSyncOperations: true,
        invokeRefreshRepoSnapshot: async () => snapV4,
        createSyncChannel: async (channelDeps, params) => {
          if (channelGate !== null) {
            await channelGate.promise;
          }
          const realChannel = await createSyncOperationChannel(
            channelDeps,
            params,
          );
          const originalClose = realChannel.close.bind(realChannel);
          let counted = false;
          return {
            ...realChannel,
            close: () => {
              if (!counted) {
                counted = true;
                closedChannelCount += 1;
              }
              originalClose();
            },
          };
        },
      });

      const gen = repoStore.selectRepo(repoId);
      repoStore.applySnapshot(snapV4, { generation: gen });
      harness.ui.repoRefs = refsV4;
      harness.ui.selectedFilePath = 'src/sync-channel-race.ts';

      // 建立有效非快进拒推（NFF）提示
      harness.repoOperationState.setRepoNonFastForwardState(
        repoId,
        true,
        'remote contains newer commits',
        {
          operationId: 'sync-push-nff-r4-p1-03',
          selectionGeneration: gen,
          worktreePath: snapV4.worktreePath,
          gitDirPath: snapV4.gitDirPath,
          headKind: snapV4.headKind,
          branchName: snapV4.headBranch,
          headOid: snapV4.headOid,
        },
      );
      expect(harness.shellDerived.activePushRejectedNff).toBe(true);

      const fileRoot = host.createHostRoot();
      const mountedFiles = mount(ClientFileList, {
        target: fileRoot,
        renderer: host.renderer,
        props: {
          get repoId() {
            return harness.slotBindings.fileListProps.repoId;
          },
          get selectionGeneration() {
            return harness.slotBindings.fileListProps.selectionGeneration;
          },
          get files() {
            return harness.slotBindings.fileListProps.files;
          },
          get allowedActions() {
            return harness.slotBindings.fileListProps.allowedActions;
          },
          get isBusy() {
            return harness.slotBindings.fileListProps.isBusy;
          },
          get needsRecovery() {
            return harness.slotBindings.fileListProps.needsRecovery;
          },
          get worktreePath() {
            return harness.slotBindings.fileListProps.worktreePath;
          },
          get stateVersion() {
            return harness.slotBindings.fileListProps.stateVersion;
          },
          get indexVersion() {
            return harness.slotBindings.fileListProps.indexVersion;
          },
          onPrepareDiscardFiles:
            harness.slotBindings.fileListProps.onPrepareDiscardFiles,
          onDiscardFiles: harness.slotBindings.fileListProps.onDiscardFiles,
          onDiscardModalOpenChange:
            harness.slotBindings.fileListProps.onDiscardModalOpenChange,
        },
      });

      const diffRoot = host.createHostRoot();
      const mountedDiff = mount(ClientDiffViewer, {
        target: diffRoot,
        renderer: host.renderer,
        props: {
          diff: makeTextDiff({
            repoId,
            repoPath: 'src/sync-channel-race.ts',
            stateVersion: 4,
            indexVersion: 3,
            sourceFingerprint: 'sha256:fp-r4-p1-03',
          }),
          get selectionGeneration() {
            return harness.slotBindings.diffViewerProps.selectionGeneration;
          },
          enableHunkActions: true,
          onApplyHunk: harness.slotBindings.diffViewerProps.onApplyHunk,
          onHunkModalOpenChange:
            harness.slotBindings.diffViewerProps.onHunkModalOpenChange,
        },
      });

      const toolbarRoot = host.createHostRoot();
      const mountedToolbar = mount(ClientToolbar, {
        target: toolbarRoot,
        renderer: host.renderer,
        props: {
          bindNativeMenu: false,
          get snapshot() {
            return harness.slotBindings.toolbarProps.snapshot;
          },
          get selectionEpoch() {
            return harness.slotBindings.toolbarProps.selectionEpoch;
          },
          get repoGeneration() {
            return harness.slotBindings.toolbarProps.repoGeneration;
          },
          get refs() {
            return harness.slotBindings.toolbarProps.refs;
          },
          get upstreamStatus() {
            return harness.slotBindings.toolbarProps.upstreamStatus;
          },
          get syncState() {
            return harness.slotBindings.toolbarProps.syncState;
          },
          get pullStrategy() {
            return harness.slotBindings.toolbarProps.pullStrategy;
          },
          get rejectedNonFastForward() {
            return harness.slotBindings.toolbarProps.rejectedNonFastForward;
          },
          get nonFastForwardDetail() {
            return harness.slotBindings.toolbarProps.nonFastForwardDetail;
          },
          get isBusy() {
            return harness.slotBindings.toolbarProps.isBusy;
          },
          get canFetch() {
            return harness.slotBindings.toolbarProps.canFetch;
          },
          get canPull() {
            return harness.slotBindings.toolbarProps.canPull;
          },
          get canPush() {
            return harness.slotBindings.toolbarProps.canPush;
          },
          get isModalOpen() {
            return harness.slotBindings.toolbarProps.isModalOpen;
          },
          get needsRecovery() {
            return harness.slotBindings.toolbarProps.needsRecovery;
          },
          get isWorkingCopyWriteBlocked() {
            return harness.slotBindings.toolbarProps.isWorkingCopyWriteBlocked;
          },
          get isSyncWriteBlocked() {
            return harness.slotBindings.toolbarProps.isSyncWriteBlocked;
          },
          enableM11cControls: true,
          deliveredWaves: APP_SHELL_DELIVERED_WAVES,
          deliveredActionIds: APP_SHELL_DELIVERED_ACTION_IDS,
          onRefreshRepo: harness.slotBindings.toolbarProps.onRefreshRepo,
          onFetchRepo: harness.slotBindings.toolbarProps.onFetchRepo,
          onPullRepo: harness.slotBindings.toolbarProps.onPullRepo,
          onPushRepo: harness.slotBindings.toolbarProps.onPushRepo,
          onSyncFetch: harness.slotBindings.toolbarProps.onSyncFetch,
          onSyncPull: harness.slotBindings.toolbarProps.onSyncPull,
          onSyncPush: harness.slotBindings.toolbarProps.onSyncPush,
          onRequestPullAfterNff:
            harness.slotBindings.toolbarProps.onRequestPullAfterNff,
          onDismissSyncError:
            harness.slotBindings.toolbarProps.onDismissSyncError,
          onControllerReady:
            harness.slotBindings.toolbarProps.onControllerReady,
        },
      });
      flushSync();

      // 场景 1：「先 Pull 整合」在通道初始化挂起期间，真实 FileDiscardDialog 打开 -> 释放通道后 0 repo_pull、保留 NFF、回收忙碌态
      const row = host.findByTestId(fileRoot, 'file-list-file-row')!;
      host.dispatchEvent(row, 'contextmenu', { clientX: 20, clientY: 30 });
      flushSync();
      host.dispatchEvent(
        host.findByTestId(fileRoot, 'file-menu-action-discard')!,
        'click',
      );
      await flushMicrotasks(4);

      channelGate = createDeferred<void>();
      const pendingPullAfterNff =
        harness.syncOps.handleRequestPullAfterNff();
      await flushMicrotasks(6);
      // 通道尚未完成前，绝不提前清除 NFF 提示
      expect(harness.shellDerived.activePushRejectedNff).toBe(true);
      expect(harness.repoOperationState.isRepoBusyNow(repoId)).toBe(true);

      // 挂起期间 prepareDiscardFiles 返回 -> 挂载真实 FileDiscardDialog
      prepareDeferred.resolve({
        repoId,
        stateVersion: 4,
        indexVersion: 3,
        expectedTargets: [
          {
            repoPath: 'src/sync-channel-race.ts',
            kind: 'RegularFile',
            contentSha256: TEST_SHA256,
            preparationToken: TEST_PREP_TOKEN,
          },
        ],
      });
      await flushMicrotasks(8);
      flushSync();
      expect(host.findByTestId(fileRoot, 'file-discard-dialog')).not.toBeNull();
      expect(harness.ui.fileDiscardDialogOpen).toBe(true);

      // 释放同步通道初始化 -> 二次核验拦截、0 IPC、NFF 完整保留、忙碌态与通道干净回收
      channelGate.resolve();
      await pendingPullAfterNff;
      await flushMicrotasks(8);
      flushSync();

      expect(pullIpcCount).toBe(0);
      expect(closedChannelCount).toBe(1);
      expect(harness.shellDerived.activePushRejectedNff).toBe(true);
      expect(
        host.findByTestId(toolbarRoot, 'push-non-fast-forward-notice'),
      ).not.toBeNull();
      expect(harness.repoOperationState.isRepoBusyNow(repoId)).toBe(false);
      expect(harness.shellDerived.isAnyOperationBusy).toBe(false);
      expect(harness.activity.cancelled).toHaveLength(1);

      // 取消关闭 FileDiscardDialog
      host.dispatchEvent(
        host.findByTestId(fileRoot, 'file-discard-cancel-btn')!,
        'click',
      );
      flushSync();
      expect(harness.ui.fileDiscardDialogOpen).toBe(false);

      // 场景 2：Fetch 在通道初始化挂起期间，真实 HunkDiscardDialog 打开 -> 释放通道后 0 repo_fetch、保留 NFF、回收忙碌态
      channelGate = createDeferred<void>();
      const pendingFetch = harness.syncOps.runSyncFetch();
      await flushMicrotasks(6);
      expect(harness.repoOperationState.isRepoBusyNow(repoId)).toBe(true);

      host.dispatchEvent(
        host.findByTestId(diffRoot, 'hunk-action-discard-0')!,
        'click',
      );
      flushSync();
      expect(host.findByTestId(diffRoot, 'hunk-discard-dialog')).not.toBeNull();
      expect(harness.ui.hunkDiscardDialogOpen).toBe(true);

      channelGate.resolve();
      const fetchRes = await pendingFetch;
      await flushMicrotasks(8);
      flushSync();

      expect(fetchRes).toBeNull();
      expect(fetchIpcCount).toBe(0);
      expect(closedChannelCount).toBe(2);
      expect(harness.shellDerived.activePushRejectedNff).toBe(true);
      expect(harness.repoOperationState.isRepoBusyNow(repoId)).toBe(false);
      expect(harness.shellDerived.isAnyOperationBusy).toBe(false);
      expect(harness.activity.cancelled).toHaveLength(2);

      // 关闭 HunkDiscardDialog
      host.dispatchEvent(
        host.findByTestId(diffRoot, 'hunk-discard-cancel-btn')!,
        'click',
      );
      flushSync();
      expect(harness.ui.hunkDiscardDialogOpen).toBe(false);

      // 场景 3：Push 在通道初始化挂起期间建立工作副本恢复锁 -> 释放通道后 0 repo_push、保留 NFF、回收忙碌态
      channelGate = createDeferred<void>();
      const pendingPush = harness.syncOps.runSyncPush();
      await flushMicrotasks(6);
      expect(harness.repoOperationState.isRepoBusyNow(repoId)).toBe(true);

      const lockSeqDuringPushInit =
        harness.repoOperationState.markRepoNeedsRecovery(
          repoId,
          '通道初始化挂起期间新建恢复锁',
          { scope: 'working_copy', generation: gen },
        );
      expect(harness.shellDerived.activeRepoNeedsRecovery).toBe(true);

      channelGate.resolve();
      const pushRes = await pendingPush;
      await flushMicrotasks(8);
      flushSync();

      expect(pushRes).toBeNull();
      expect(pushIpcCount).toBe(0);
      expect(closedChannelCount).toBe(3);
      expect(harness.shellDerived.activePushRejectedNff).toBe(true);
      expect(harness.repoOperationState.isRepoBusyNow(repoId)).toBe(false);
      expect(harness.shellDerived.isAnyOperationBusy).toBe(false);
      expect(harness.activity.cancelled).toHaveLength(3);

      // 场景 4：解除恢复锁后打开 branch-op-dialog 再发起 Fetch，二次核验绝不把自身 busy 或 branch-op-dialog 误判为阻断
      harness.repoOperationState.clearRepoNeedsRecovery(repoId, {
        scope: 'working_copy',
        generation: gen,
        lockSeq: lockSeqDuringPushInit,
      });
      harness.ui.branchOpDialog = {
        kind: 'rename',
        repoId,
        generation: gen,
        entry: refsV4.localBranches[0],
        newName: 'main-renamed',
        touched: false,
        submitting: false,
        error: null,
      };
      channelGate = null;
      flushSync();

      const allowedFetch = await harness.syncOps.runSyncFetch();
      expect(allowedFetch).not.toBeNull();
      expect(fetchIpcCount).toBe(1);
      expect(harness.repoOperationState.isRepoBusyNow(repoId)).toBe(false);

      harness.ui.branchOpDialog = null;
      unmount(mountedToolbar);
      unmount(mountedDiff);
      unmount(mountedFiles);
    } finally {
      restoreGlobals();
    }
  });

  it('R4-P2-01：HunkDiscardDialog、FileDiscardDialog 与 FileMenu 取消后在同一同步栈内立即回放旧确认/操作监听器不抛空引用异常且 0 写请求', async () => {
    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    try {
      const ClientDiffViewer = await compileClientSvelteComponent<
        Record<string, unknown>
      >('src/components/diff-viewer/DiffViewer.svelte', host.renderer);
      const ClientFileList = await compileClientSvelteComponent<
        Record<string, unknown>
      >('src/components/working-copy/FileList.svelte', host.renderer);

      const triggerSameStack = (
        el: InMemoryElement,
        listeners: Array<(...args: unknown[]) => unknown>,
        type = 'click',
      ): void => {
        for (const fn of listeners) {
          fn({
            type,
            target: el,
            currentTarget: el,
            preventDefault() {},
            stopPropagation() {},
          });
        }
      };

      // 1. HunkDiscardDialog：同栈连续触发取消与旧确认监听器（中间不 flushSync）
      const applyHunkCalls: ApplyHunkRequest[] = [];
      const diffRoot = host.createHostRoot();
      const mountedDiff = mount(ClientDiffViewer, {
        target: diffRoot,
        renderer: host.renderer,
        props: {
          diff: makeTextDiff({
            repoId: 'repo-r4-p2-01',
            repoPath: 'src/same-stack.ts',
            stateVersion: 4,
            indexVersion: 2,
            sourceFingerprint: 'sha256:fp-r4-p2-01',
          }),
          selectionGeneration: 1,
          enableHunkActions: true,
          onApplyHunk: async (req: ApplyHunkRequest) => {
            applyHunkCalls.push(req);
            return makeSnapshot({ repoId: req.repoId, stateVersion: 5 });
          },
        },
      });
      flushSync();

      host.dispatchEvent(
        host.findByTestId(diffRoot, 'hunk-action-discard-0')!,
        'click',
      );
      flushSync();
      const hunkCancelBtn = host.findByTestId(
        diffRoot,
        'hunk-discard-cancel-btn',
      )!;
      const hunkConfirmBtn = host.findByTestId(
        diffRoot,
        'hunk-discard-confirm-btn',
      )!;
      const hunkCancelListeners = [...(hunkCancelBtn.listeners.get('click') ?? [])];
      const hunkConfirmListeners = [
        ...(hunkConfirmBtn.listeners.get('click') ?? []),
      ];

      expect(() => {
        triggerSameStack(hunkCancelBtn, hunkCancelListeners);
        // 同一同步栈立即回放旧确认监听器（此时父组件已置空 pending，子组件 onDestroy 尚未执行）
        triggerSameStack(hunkConfirmBtn, hunkConfirmListeners);
      }).not.toThrow();
      await flushMicrotasks();
      flushSync();
      expect(applyHunkCalls).toHaveLength(0);
      unmount(mountedDiff);

      // 2. FileDiscardDialog & 3. FileMenu：同栈连续触发取消/关闭与旧操作监听器
      const entry = makeFileEntry({
        repoPath: 'src/same-stack-file.ts',
        indexStatus: 'Unmodified',
        worktreeStatus: 'Modified',
      });
      const discardCalls: DiscardFilesRequest[] = [];
      const stageCalls: string[][] = [];
      const fileRoot = host.createHostRoot();
      const mountedFiles = mount(ClientFileList, {
        target: fileRoot,
        renderer: host.renderer,
        props: {
          repoId: 'repo-r4-p2-01',
          selectionGeneration: 1,
          files: [entry],
          stateVersion: 4,
          indexVersion: 2,
          worktreePath: '/workspace/turret',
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
          onStagePaths: async (paths: string[]) => {
            stageCalls.push(paths);
          },
          onPrepareDiscardFiles: async (req: PrepareDiscardFilesRequest) => ({
            repoId: req.repoId,
            stateVersion: 4,
            indexVersion: 2,
            expectedTargets: [
              {
                repoPath: 'src/same-stack-file.ts',
                kind: 'RegularFile',
                contentSha256: TEST_SHA256,
                preparationToken: TEST_PREP_TOKEN,
              },
            ],
          }),
          onDiscardFiles: async (req: DiscardFilesRequest) => {
            discardCalls.push(req);
            return {
              snapshot: makeSnapshot({
                repoId: req.repoId,
                stateVersion: 5,
                indexVersion: 2,
                files: [],
              }),
              results: [
                { repoPath: 'src/same-stack-file.ts', kind: 'RestoredTracked' },
              ],
            };
          },
        },
      });
      flushSync();

      const fileRow = host.findByTestId(fileRoot, 'file-list-file-row')!;

      // 2. FileDiscardDialog 同栈取消 + 立即回放旧确认监听器
      host.dispatchEvent(fileRow, 'contextmenu', { clientX: 20, clientY: 30 });
      flushSync();
      host.dispatchEvent(
        host.findByTestId(fileRoot, 'file-menu-action-discard')!,
        'click',
      );
      await flushMicrotasks();
      flushSync();

      const fileCancelBtn = host.findByTestId(
        fileRoot,
        'file-discard-cancel-btn',
      )!;
      const fileConfirmBtn = host.findByTestId(
        fileRoot,
        'file-discard-confirm-btn',
      )!;
      const fileCancelListeners = [...(fileCancelBtn.listeners.get('click') ?? [])];
      const fileConfirmListeners = [
        ...(fileConfirmBtn.listeners.get('click') ?? []),
      ];

      expect(() => {
        triggerSameStack(fileCancelBtn, fileCancelListeners);
        triggerSameStack(fileConfirmBtn, fileConfirmListeners);
      }).not.toThrow();
      await flushMicrotasks();
      flushSync();
      expect(discardCalls).toHaveLength(0);

      // 3. FileMenu 同栈 Escape 取消 + 立即回放旧 Stage 监听器
      host.dispatchEvent(fileRow, 'contextmenu', { clientX: 20, clientY: 30 });
      flushSync();
      const menuEl = host.findByTestId(fileRoot, 'file-context-menu')!;
      const menuStageBtn = host.findByTestId(
        fileRoot,
        'file-menu-action-stage',
      )!;
      const menuKeyListeners = [...(menuEl.listeners.get('keydown') ?? [])];
      const menuStageListeners = [...(menuStageBtn.listeners.get('click') ?? [])];

      expect(() => {
        for (const fn of menuKeyListeners) {
          fn({
            type: 'keydown',
            key: 'Escape',
            target: menuEl,
            currentTarget: menuEl,
            preventDefault() {},
            stopPropagation() {},
          });
        }
        triggerSameStack(menuStageBtn, menuStageListeners);
      }).not.toThrow();
      await flushMicrotasks();
      flushSync();
      expect(stageCalls).toHaveLength(0);

      unmount(mountedFiles);
    } finally {
      restoreGlobals();
    }
  });
});

describe('12B.3 第 6 轮定点收口回归（R5-P1-01 / R5-P1-02 / R5-P1-03 / R5-P1-04）', () => {
  it('R5-P1-01：完整 App.svelte 与真实主壳在同仓切换 Working Copy ↔ History 后保留并继承 Diff 确认要求，再拒收继续阻断、合法新 Diff 后解锁', async () => {
    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    try {
      const ClientApp = await compileClientSvelteComponent<
        Record<string, unknown>
      >('src/App.svelte', host.renderer);
      const ClientDiffViewer = await compileClientSvelteComponent<
        Record<string, unknown>
      >('src/components/diff-viewer/DiffViewer.svelte', host.renderer);
      const ClientFileList = await compileClientSvelteComponent<
        Record<string, unknown>
      >('src/components/working-copy/FileList.svelte', host.renderer);
      const ClientToolbar = await compileClientSvelteComponent<
        Record<string, unknown>
      >('src/components/toolbar/Toolbar.svelte', host.renderer);

      // === Part A：真实完整 App.svelte 视图切换（Working Copy -> History -> Working Copy）===
      const appRepoId = 'repo-r5-p1-01-app';
      const appEntry = makeFileEntry({
        repoPath: 'src/view-switch.ts',
        indexStatus: 'Unmodified',
        worktreeStatus: 'Modified',
      });
      const appSnapV4 = makeSnapshot({
        repoId: appRepoId,
        stateVersion: 4,
        indexVersion: 3,
        files: [appEntry],
      });
      const appRefsV4 = makeUpstreamRefTree(
        appRepoId,
        4,
        appSnapV4.headOid ?? undefined,
      );

      let appDiffFetchCount = 0;
      let appStagePathsIpcCount = 0;
      let appApplyHunkIpcCount = 0;

      setIpcTransportAdapter({
        async invoke<T>(
          command: string,
          args?: Record<string, unknown>,
        ): Promise<T> {
          if (command === IPC_COMMANDS.PING) {
            const req = args?.request as { nonce?: string } | undefined;
            return {
              pong: 'pong',
              nonce: req?.nonce ?? '',
              serverTimeMs: Date.now(),
            } as T;
          }
          if (command === IPC_COMMANDS.APP_BOOTSTRAP) {
            return {
              platform: 'macos',
              appVersion: '0.1.0',
              isolatedMode: false,
              thresholds: {
                maxDiffLines: 10000,
                maxDiffBytes: 2 * 1024 * 1024,
                maxLineChars: 4000,
                chunkLines: 400,
                chunkBytes: 128 * 1024,
              },
            } as T;
          }
          if (command === IPC_COMMANDS.ACTION_DISPATCH) {
            const actionId = String(args?.actionId ?? '');
            if (actionId === 'ai.secret.status') {
              return { configured: false, activeConfigVersion: 0 } as T;
            }
            if (actionId.startsWith('window.bound_repo_snapshot')) {
              return { bound: false, snapshot: null } as T;
            }
            return { ok: true } as T;
          }
          if (command === IPC_COMMANDS.BOOKMARKS_LIST) {
            return {
              schemaVersion: 1,
              folders: [],
              bookmarks: [],
              recentRepos: [],
            } as T;
          }
          if (command === IPC_COMMANDS.REPO_LIST_REFS) {
            return appRefsV4 as T;
          }
          if (command === IPC_COMMANDS.REPO_LIST_HISTORY) {
            return {
              repoId: appRepoId,
              refName: 'HEAD',
              items: [],
              nextCursor: null,
              hasMore: false,
            } as T;
          }
          if (command === IPC_COMMANDS.REPO_GET_SNAPSHOT) {
            return appSnapV4 as T;
          }
          if (command === IPC_COMMANDS.REPO_GET_DIFF) {
            appDiffFetchCount += 1;
            const req = args?.request as DiffRequest;
            // 第 1 次初始合法；第 2 次自动重拉拒收；第 3 次切回重挂载拒收；第 4 次手动 Refresh 再次拒收；第 5 次手动 Refresh 合法恢复
            const useBadRequestId =
              appDiffFetchCount === 2 ||
              appDiffFetchCount === 3 ||
              appDiffFetchCount === 4;
            return makeTextDiff({
              repoId: req.repoId,
              repoPath: req.repoPath,
              basis: req.basis,
              stateVersion: req.stateVersion,
              indexVersion: req.indexVersion,
              requestId: useBadRequestId
                ? `req-app-bad-${appDiffFetchCount}`
                : (req.requestId ?? `req-app-ok-${appDiffFetchCount}`),
              sourceFingerprint: 'sha256:fp-r5-p1-01-app',
            }) as T;
          }
          if (command === IPC_COMMANDS.REPO_APPLY_HUNK) {
            appApplyHunkIpcCount += 1;
            throw {
              code: 'IoError',
              message: 'Hunk applied but post-write rescan failed',
              retryable: true,
              details: {
                needsRecovery: true,
                writeSucceeded: true,
                rescanError: 'post-write rescan timeout',
              },
              latestStateVersion: 4,
              latestIndexVersion: 3,
            } satisfies CommandError;
          }
          if (command === IPC_COMMANDS.REPO_STAGE_PATHS) {
            appStagePathsIpcCount += 1;
            return makeSnapshot({
              ...appSnapV4,
              stateVersion: 5,
              indexVersion: 4,
              files: [
                makeFileEntry({
                  repoPath: 'src/view-switch.ts',
                  indexStatus: 'Modified',
                  worktreeStatus: 'Unmodified',
                }),
              ],
            }) as T;
          }
          return appSnapV4 as T;
        },
      });

      const appGen = repoStore.selectRepo(appRepoId);
      repoStore.applySnapshot(appSnapV4, { generation: appGen });

      const appRoot = host.createHostRoot();
      const mountedApp = mount(ClientApp, {
        target: appRoot,
        renderer: host.renderer,
        props: { windowLabel: 'main' },
      });
      await flushMicrotasks(20);
      flushSync();

      // 选中文件以加载初始合法 Diff #1
      host.dispatchEvent(
        host.findByTestId(appRoot, 'file-list-file-row')!,
        'click',
      );
      await flushMicrotasks(16);
      flushSync();
      expect(appDiffFetchCount).toBe(1);
      expect(host.findByTestId(appRoot, 'branch-recovery-banner')).toBeNull();

      // 1. 点击 Stage Hunk -> needsRecovery: true -> 自动重拉 Diff #2 因错误 requestId 拒收，建立要求 Diff 确认的恢复锁
      host.dispatchEvent(
        host.findByTestId(appRoot, 'hunk-action-stage-0')!,
        'click',
      );
      await flushMicrotasks(24);
      flushSync();
      expect(appApplyHunkIpcCount).toBe(1);
      expect(appDiffFetchCount).toBe(2);
      expect(
        host.findByTestId(appRoot, 'branch-recovery-banner'),
      ).not.toBeNull();
      expect(
        host
          .findByTestId(appRoot, 'file-list-stage-all')
          ?.getAttribute('disabled'),
      ).not.toBeNull();

      // 2. 同仓切换至 History 视图（真实卸载 DiffViewer），再切回 Working Copy 视图（重新挂载 DiffViewer）
      host.dispatchEvent(
        host.findByTestId(appRoot, 'shell-view-tab-history')!,
        'click',
      );
      await flushMicrotasks(12);
      flushSync();
      expect(host.findByTestId(appRoot, 'diff-viewer-root')).toBeNull();
      expect(
        host.findByTestId(appRoot, 'branch-recovery-banner'),
      ).not.toBeNull();

      host.dispatchEvent(
        host.findByTestId(appRoot, 'shell-view-tab-working-copy')!,
        'click',
      );
      await flushMicrotasks(20);
      flushSync();
      expect(host.findByTestId(appRoot, 'diff-viewer-root')).not.toBeNull();
      expect(appDiffFetchCount).toBe(3);
      expect(
        host.findByTestId(appRoot, 'branch-recovery-banner'),
      ).not.toBeNull();

      // 3. 点击工具栏 Refresh 返回同版本快照且 Diff #4 再次拒收 -> 恢复横幅仍在、Stage All 仍禁用且 0 新增 IPC
      await new Promise((resolve) => setTimeout(resolve, 95));
      host.dispatchEvent(
        host.findByTestId(appRoot, 'toolbar-btn-refresh')!,
        'click',
      );
      await flushMicrotasks(24);
      flushSync();
      expect(appDiffFetchCount).toBe(4);
      expect(
        host.findByTestId(appRoot, 'branch-recovery-banner'),
      ).not.toBeNull();
      expect(
        host
          .findByTestId(appRoot, 'file-list-stage-all')
          ?.getAttribute('disabled'),
      ).not.toBeNull();

      host.dispatchEvent(
        host.findByTestId(appRoot, 'file-list-stage-all')!,
        'click',
      );
      await actionsStore.dispatchAction('working_copy.stage_all', {
        focusScope: 'file_list',
        isTextInputFocused: false,
        hasRepo: true,
        hasSelection: true,
        hasStagedChanges: false,
        hasUnstagedChanges: true,
        hasActiveOperation: false,
        hasUpstream: true,
        isBusy: false,
      });
      await flushMicrotasks(8);
      expect(appStagePathsIpcCount).toBe(0);

      // 4. 再次点击工具栏 Refresh 返回合法新 Diff #5 -> 主壳恢复横幅消失、Stage All 变可用并可正常发出 Stage IPC
      await new Promise((resolve) => setTimeout(resolve, 95));
      host.dispatchEvent(
        host.findByTestId(appRoot, 'toolbar-btn-refresh')!,
        'click',
      );
      await flushMicrotasks(24);
      flushSync();
      expect(appDiffFetchCount).toBe(5);
      expect(host.findByTestId(appRoot, 'branch-recovery-banner')).toBeNull();
      expect(
        host
          .findByTestId(appRoot, 'file-list-stage-all')
          ?.getAttribute('disabled'),
      ).toBeNull();

      host.dispatchEvent(
        host.findByTestId(appRoot, 'file-list-stage-all')!,
        'click',
      );
      await flushMicrotasks(12);
      expect(appStagePathsIpcCount).toBe(1);

      unmount(mountedApp);

      // === Part B：真实主壳装配显式核验 activeRepoNeedsRecovery / activeRepoRequiresDiffConfirmation ===
      repoStore.reset();
      const repoId = 'repo-r5-p1-01-harness';
      const entry = makeFileEntry({
        repoPath: 'src/view-switch-harness.ts',
        indexStatus: 'Unmodified',
        worktreeStatus: 'Modified',
      });
      const snapV4 = makeSnapshot({
        repoId,
        stateVersion: 4,
        indexVersion: 3,
        files: [entry],
      });

      let harnessDiffFetchCount = 0;
      let harnessStageIpcCount = 0;

      setIpcTransportAdapter({
        async invoke<T>(command: string): Promise<T> {
          if (command === IPC_COMMANDS.REPO_APPLY_HUNK) {
            throw {
              code: 'IoError',
              message: 'Hunk applied but rescan failed',
              retryable: true,
              details: {
                needsRecovery: true,
                writeSucceeded: true,
                rescanError: 'rescan timeout',
              },
              latestStateVersion: 4,
              latestIndexVersion: 3,
            } satisfies CommandError;
          }
          if (command === IPC_COMMANDS.REPO_STAGE_PATHS) {
            harnessStageIpcCount += 1;
            return makeSnapshot({
              ...snapV4,
              stateVersion: 5,
              indexVersion: 4,
            }) as T;
          }
          return snapV4 as T;
        },
      });

      const harness = createProductionShellTestHarness({
        invokeRefreshRepoSnapshot: async () => snapV4,
      });
      const gen = repoStore.selectRepo(repoId);
      repoStore.applySnapshot(snapV4, { generation: gen });
      harness.ui.selectedFilePath = 'src/view-switch-harness.ts';
      const actionEffects = createShellStageEffects(harness);

      const sharedFetcher = async (req: DiffRequest) => {
        harnessDiffFetchCount += 1;
        const badReqId =
          harnessDiffFetchCount === 2 ||
          harnessDiffFetchCount === 3 ||
          harnessDiffFetchCount === 4;
        return makeTextDiff({
          repoId: req.repoId,
          repoPath: req.repoPath,
          basis: req.basis,
          stateVersion: req.stateVersion,
          indexVersion: req.indexVersion,
          requestId: badReqId
            ? `req-h-bad-${harnessDiffFetchCount}`
            : (req.requestId ?? `req-h-ok-${harnessDiffFetchCount}`),
          sourceFingerprint: 'sha256:fp-r5-p1-01-harness',
        });
      };

      const mountDiff = () => {
        const root = host.createHostRoot();
        const instance = mount(ClientDiffViewer, {
          target: root,
          renderer: host.renderer,
          props: {
            get target() {
              return harness.slotBindings.diffViewerProps.target;
            },
            get fileStatus() {
              return harness.slotBindings.diffViewerProps.fileStatus;
            },
            get selectionGeneration() {
              return harness.slotBindings.diffViewerProps.selectionGeneration;
            },
            get hunkRecoveryBlocked() {
              return harness.slotBindings.diffViewerProps.hunkRecoveryBlocked;
            },
            get hunkRecoveryReason() {
              return harness.slotBindings.diffViewerProps.hunkRecoveryReason;
            },
            get hunkRecoveryRepoId() {
              return harness.slotBindings.diffViewerProps.hunkRecoveryRepoId;
            },
            get hunkDiffConfirmationRequired() {
              return harness.slotBindings.diffViewerProps
                .hunkDiffConfirmationRequired;
            },
            get hunkRecoveryLockSeq() {
              return harness.slotBindings.diffViewerProps.hunkRecoveryLockSeq;
            },
            get refreshSuccessGeneration() {
              return harness.slotBindings.diffViewerProps
                .refreshSuccessGeneration;
            },
            get refreshAttemptGeneration() {
              return harness.slotBindings.diffViewerProps
                .refreshAttemptGeneration;
            },
            enableHunkActions: true,
            fetcher: sharedFetcher,
            onApplyHunk: harness.slotBindings.diffViewerProps.onApplyHunk,
            onRefreshAfterHunk:
              harness.slotBindings.diffViewerProps.onRefreshAfterHunk,
            onHunkFeedback:
              harness.slotBindings.diffViewerProps.onHunkFeedback,
            onRecoveryBlockChange:
              harness.slotBindings.diffViewerProps.onRecoveryBlockChange,
          },
        });
        return { root, instance };
      };

      let diffMount = mountDiff();
      const fileRoot = host.createHostRoot();
      const mountedFiles = mount(ClientFileList, {
        target: fileRoot,
        renderer: host.renderer,
        props: {
          get repoId() {
            return harness.slotBindings.fileListProps.repoId;
          },
          get selectionGeneration() {
            return harness.slotBindings.fileListProps.selectionGeneration;
          },
          get files() {
            return harness.slotBindings.fileListProps.files;
          },
          get allowedActions() {
            return harness.slotBindings.fileListProps.allowedActions;
          },
          get isBusy() {
            return harness.slotBindings.fileListProps.isBusy;
          },
          get needsRecovery() {
            return harness.slotBindings.fileListProps.needsRecovery;
          },
          get recoveryReason() {
            return harness.slotBindings.fileListProps.recoveryReason;
          },
          get refreshSuccessGeneration() {
            return harness.slotBindings.fileListProps.refreshSuccessGeneration;
          },
          get stateVersion() {
            return harness.slotBindings.fileListProps.stateVersion;
          },
          get indexVersion() {
            return harness.slotBindings.fileListProps.indexVersion;
          },
          onStagePaths: harness.slotBindings.fileListProps.onStagePaths,
          onStageAll: harness.slotBindings.fileListProps.onStageAll,
          onRequestRefresh: harness.slotBindings.fileListProps.onRequestRefresh,
          onRecoveryBlockChange:
            harness.slotBindings.fileListProps.onRecoveryBlockChange,
        },
      });
      const toolbarRoot = host.createHostRoot();
      const mountedToolbar = mount(ClientToolbar, {
        target: toolbarRoot,
        renderer: host.renderer,
        props: {
          bindNativeMenu: false,
          get snapshot() {
            return harness.slotBindings.toolbarProps.snapshot;
          },
          get selectionEpoch() {
            return harness.slotBindings.toolbarProps.selectionEpoch;
          },
          get repoGeneration() {
            return harness.slotBindings.toolbarProps.repoGeneration;
          },
          get isBusy() {
            return harness.slotBindings.toolbarProps.isBusy;
          },
          get needsRecovery() {
            return harness.slotBindings.toolbarProps.needsRecovery;
          },
          get isWorkingCopyWriteBlocked() {
            return harness.slotBindings.toolbarProps.isWorkingCopyWriteBlocked;
          },
          get isSyncWriteBlocked() {
            return harness.slotBindings.toolbarProps.isSyncWriteBlocked;
          },
          deliveredWaves: APP_SHELL_DELIVERED_WAVES,
          deliveredActionIds: APP_SHELL_DELIVERED_ACTION_IDS,
          onRefreshRepo: harness.slotBindings.toolbarProps.onRefreshRepo,
          onSnapshotUpdated:
            harness.slotBindings.toolbarProps.onSnapshotUpdated,
          onControllerReady:
            harness.slotBindings.toolbarProps.onControllerReady,
        },
      });

      await flushMicrotasks(12);
      flushSync();
      expect(harnessDiffFetchCount).toBe(1);

      // 自动重拉拒收建锁
      host.dispatchEvent(
        host.findByTestId(diffMount.root, 'hunk-action-stage-0')!,
        'click',
      );
      await flushMicrotasks(24);
      flushSync();
      expect(harness.shellDerived.activeRepoNeedsRecovery).toBe(true);
      expect(harness.shellDerived.activeRepoRequiresDiffConfirmation).toBe(
        true,
      );

      // 模拟同仓切 History 卸载 DiffViewer -> 严禁降级 requiresDiffConfirmation
      harness.ui.activeView = 'history';
      unmount(diffMount.instance);
      flushSync();
      expect(harness.shellDerived.activeRepoNeedsRecovery).toBe(true);
      expect(harness.shellDerived.activeRepoRequiresDiffConfirmation).toBe(
        true,
      );

      // 切回 Working Copy 重新挂载 DiffViewer（重挂载后初始 Diff #3 继续拒收）
      harness.ui.activeView = 'working_copy';
      diffMount = mountDiff();
      await flushMicrotasks(16);
      flushSync();
      expect(harnessDiffFetchCount).toBe(3);

      // 手动 Refresh #1 返回同版本快照且 Diff #4 再次拒收 -> 锁保持、Stage All 禁用且 0 新增 IPC
      const toolbarCtrl = harness.ui.activeToolbarController!;
      await toolbarCtrl.dispatch('repo.refresh', 'toolbar_button');
      await flushMicrotasks(24);
      flushSync();
      expect(harnessDiffFetchCount).toBe(4);
      expect(harness.shellDerived.activeRepoNeedsRecovery).toBe(true);
      expect(harness.shellDerived.activeRepoRequiresDiffConfirmation).toBe(
        true,
      );
      expect(harness.shellDerived.canStageWorkingCopyNow).toBe(false);
      expect(
        host
          .findByTestId(fileRoot, 'file-list-stage-all')
          ?.getAttribute('disabled'),
      ).not.toBeNull();
      await actionEffects.onStageAll();
      expect(harnessStageIpcCount).toBe(0);

      // 手动 Refresh #2 返回合法新 Diff #5 -> 干净解锁
      await new Promise((resolve) => setTimeout(resolve, 95));
      await toolbarCtrl.dispatch('repo.refresh', 'toolbar_button');
      await flushMicrotasks(24);
      flushSync();
      expect(harnessDiffFetchCount).toBe(5);
      expect(harness.shellDerived.activeRepoNeedsRecovery).toBe(false);
      expect(harness.shellDerived.activeRepoRequiresDiffConfirmation).toBe(
        false,
      );
      expect(harness.shellDerived.canStageWorkingCopyNow).toBe(true);

      await actionEffects.onStageAll();
      expect(harnessStageIpcCount).toBe(1);

      unmount(mountedToolbar);
      unmount(mountedFiles);
      unmount(diffMount.instance);
    } finally {
      restoreGlobals();
    }
  });

  it('R5-P1-02：挂起 Composer 旧重扫 -> Stage 失败建锁 -> 发起在途工具栏 Refresh -> 释放旧重扫返回同版本快照并令工具栏刷新失败 -> 恢复锁仍有效且有效刷新计数为 0、Stage IPC 累计仍为 1', async () => {
    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    try {
      const ClientComposer = await compileClientSvelteComponent<
        Record<string, unknown>
      >('src/components/working-copy/Composer.svelte', host.renderer);
      const ClientFileList = await compileClientSvelteComponent<
        Record<string, unknown>
      >('src/components/working-copy/FileList.svelte', host.renderer);
      const ClientToolbar = await compileClientSvelteComponent<
        Record<string, unknown>
      >('src/components/toolbar/Toolbar.svelte', host.renderer);

      const repoId = 'repo-r5-p1-02';
      const entry = makeFileEntry({
        repoPath: 'src/composer-race.ts',
        indexStatus: 'Modified',
        worktreeStatus: 'Modified',
      });
      const snapV4 = makeSnapshot({
        repoId,
        stateVersion: 4,
        indexVersion: 3,
        files: [entry],
      });

      const composerOldRescanDeferred = createDeferred<RepoSnapshot>();
      const toolbarNewRefreshDeferred = createDeferred<RepoSnapshot>();
      let refreshInvokeSeq = 0;
      let stageIpcCount = 0;

      setIpcTransportAdapter({
        async invoke<T>(command: string): Promise<T> {
          if (command === IPC_COMMANDS.REPO_COMMIT) {
            throw {
              code: 'StaleState',
              message: 'Repository state version changed before commit',
              retryable: true,
              details: null,
              latestStateVersion: 4,
              latestIndexVersion: 3,
            } satisfies CommandError;
          }
          if (command === IPC_COMMANDS.REPO_STAGE_PATHS) {
            stageIpcCount += 1;
            throw {
              code: 'IoError',
              message: 'Stage succeeded but post-write rescan failed',
              retryable: true,
              details: {
                needsRecovery: true,
                writeSucceeded: true,
                rescanError: 'post-write rescan failed',
              },
              latestStateVersion: 4,
              latestIndexVersion: 3,
            } satisfies CommandError;
          }
          return snapV4 as T;
        },
      });

      const harness = createProductionShellTestHarness({
        invokeRefreshRepoSnapshot: async () => {
          refreshInvokeSeq += 1;
          // #1：提交失败自动重扫失败，使 Composer 保持「需要刷新最新快照」复核状态
          if (refreshInvokeSeq === 1) {
            throw {
              code: 'IoError',
              message: 'Initial commit-failure rescan failed',
              retryable: true,
              details: null,
            } satisfies CommandError;
          }
          // #2：Composer 点击「刷新最新快照」发起的建锁前旧重扫（挂起）
          if (refreshInvokeSeq === 2) {
            return await composerOldRescanDeferred.promise;
          }
          // #3：Stage 失败触发的自动补偿刷新失败（保留工作副本恢复锁）
          if (refreshInvokeSeq === 3) {
            throw {
              code: 'IoError',
              message: 'Stage compensating refresh failed',
              retryable: true,
              details: null,
            } satisfies CommandError;
          }
          // #4：工具栏手动 Refresh（挂起，最终失败）
          return await toolbarNewRefreshDeferred.promise;
        },
      });

      const gen = repoStore.selectRepo(repoId);
      repoStore.applySnapshot(snapV4, { generation: gen });
      const actionEffects = createShellStageEffects(harness);

      const composerRoot = host.createHostRoot();
      const mountedComposer = mount(ClientComposer, {
        target: composerRoot,
        renderer: host.renderer,
        props: {
          store: draftStore,
          get snapshot() {
            return harness.slotBindings.composerProps.snapshot;
          },
          get refs() {
            return harness.slotBindings.composerProps.refs;
          },
          get isBusy() {
            return harness.slotBindings.composerProps.isBusy;
          },
          commitExecutor: harness.slotBindings.composerProps.commitExecutor,
          refreshSnapshot: harness.slotBindings.composerProps.refreshSnapshot,
          onCommitSuccess: harness.slotBindings.composerProps.onCommitSuccess,
          onAmendChange: harness.slotBindings.composerProps.onAmendChange,
        },
      });

      const fileRoot = host.createHostRoot();
      const mountedFiles = mount(ClientFileList, {
        target: fileRoot,
        renderer: host.renderer,
        props: {
          get repoId() {
            return harness.slotBindings.fileListProps.repoId;
          },
          get selectionGeneration() {
            return harness.slotBindings.fileListProps.selectionGeneration;
          },
          get files() {
            return harness.slotBindings.fileListProps.files;
          },
          get allowedActions() {
            return harness.slotBindings.fileListProps.allowedActions;
          },
          get isBusy() {
            return harness.slotBindings.fileListProps.isBusy;
          },
          get needsRecovery() {
            return harness.slotBindings.fileListProps.needsRecovery;
          },
          get recoveryReason() {
            return harness.slotBindings.fileListProps.recoveryReason;
          },
          get refreshSuccessGeneration() {
            return harness.slotBindings.fileListProps.refreshSuccessGeneration;
          },
          get stateVersion() {
            return harness.slotBindings.fileListProps.stateVersion;
          },
          get indexVersion() {
            return harness.slotBindings.fileListProps.indexVersion;
          },
          onStagePaths: harness.slotBindings.fileListProps.onStagePaths,
          onStageAll: harness.slotBindings.fileListProps.onStageAll,
          onRequestRefresh: harness.slotBindings.fileListProps.onRequestRefresh,
          onRecoveryBlockChange:
            harness.slotBindings.fileListProps.onRecoveryBlockChange,
        },
      });

      const toolbarRoot = host.createHostRoot();
      const mountedToolbar = mount(ClientToolbar, {
        target: toolbarRoot,
        renderer: host.renderer,
        props: {
          bindNativeMenu: false,
          get snapshot() {
            return harness.slotBindings.toolbarProps.snapshot;
          },
          get selectionEpoch() {
            return harness.slotBindings.toolbarProps.selectionEpoch;
          },
          get repoGeneration() {
            return harness.slotBindings.toolbarProps.repoGeneration;
          },
          get isBusy() {
            return harness.slotBindings.toolbarProps.isBusy;
          },
          get needsRecovery() {
            return harness.slotBindings.toolbarProps.needsRecovery;
          },
          get isWorkingCopyWriteBlocked() {
            return harness.slotBindings.toolbarProps.isWorkingCopyWriteBlocked;
          },
          get isSyncWriteBlocked() {
            return harness.slotBindings.toolbarProps.isSyncWriteBlocked;
          },
          deliveredWaves: APP_SHELL_DELIVERED_WAVES,
          deliveredActionIds: APP_SHELL_DELIVERED_ACTION_IDS,
          onRefreshRepo: harness.slotBindings.toolbarProps.onRefreshRepo,
          onSnapshotUpdated:
            harness.slotBindings.toolbarProps.onSnapshotUpdated,
          onControllerReady:
            harness.slotBindings.toolbarProps.onControllerReady,
        },
      });
      flushSync();

      // 1. 触发一次失败提交使 Composer 进入「需要确认最新仓库快照」复核状态
      draftStore.setSubject('feat: test composer rescan race');
      await draftStore.commit(
        {
          repoId,
          stateVersion: 4,
          indexVersion: 3,
          expectedHeadOid: snapV4.headOid,
        },
        harness.slotBindings.composerProps.commitExecutor,
        {
          refreshSnapshot: harness.slotBindings.composerProps.refreshSnapshot,
        },
      );
      await flushMicrotasks(12);
      flushSync();
      expect(draftStore.requiresRefreshReview).toBe(true);
      const refreshBtn = host.findByTestId(
        composerRoot,
        'composer-refresh-snapshot-button',
      )!;
      expect(refreshBtn).not.toBeNull();

      // 2. 点击 Composer 的「刷新最新快照」，挂起建锁前旧重扫（#2）
      host.dispatchEvent(refreshBtn, 'click');
      await flushMicrotasks(8);
      expect(refreshInvokeSeq).toBe(2);

      // 3. 点击 FileList 的 Stage All 模拟写后重扫失败及自动补偿失败（#3），建立工作副本恢复锁
      host.dispatchEvent(
        host.findByTestId(fileRoot, 'file-list-stage-all')!,
        'click',
      );
      await flushMicrotasks(20);
      flushSync();
      expect(stageIpcCount).toBe(1);
      expect(refreshInvokeSeq).toBe(3);
      expect(harness.repoOperationState.isRepoNeedsRecovery(repoId, gen)).toBe(
        true,
      );
      expect(harness.shellDerived.canStageWorkingCopyNow).toBe(false);

      // 4. 发起工具栏 Refresh（#4）并保持其在途（此时 pendingManualRefresh 持有新手刷令牌）
      const toolbarCtrl = harness.ui.activeToolbarController!;
      const pendingToolbarRefresh = toolbarCtrl.dispatch(
        'repo.refresh',
        'toolbar_button',
      );
      await flushMicrotasks(8);
      expect(refreshInvokeSeq).toBe(4);
      expect(harness.ui.pendingManualRefresh).not.toBeNull();

      // 5. 释放建锁前挂起的 Composer 旧重扫，返回原同版本 v4/i3 快照；
      // 同时验证即使外部误把无 WeakMap 元数据的旧快照直接传入 handleIncomingSnapshot，也绝不可借用 pendingManualRefresh
      composerOldRescanDeferred.resolve(snapV4);
      await flushMicrotasks(16);
      harness.repoSnapshot.handleIncomingSnapshot({ ...snapV4 });
      await flushMicrotasks(8);
      flushSync();

      expect(harness.repoOperationState.isRepoNeedsRecovery(repoId, gen)).toBe(
        true,
      );
      expect(harness.shellDerived.activeRepoRefreshSuccessSeq).toBe(0);
      expect(harness.shellDerived.canStageWorkingCopyNow).toBe(false);

      // 6. 令工具栏 Refresh 最终失败 -> 锁仍有效、有效恢复刷新计数仍为 0、Stage All 仍禁用且 Stage IPC 累计仍为 1
      toolbarNewRefreshDeferred.reject({
        code: 'IoError',
        message: 'Toolbar manual refresh failed',
        retryable: true,
        details: null,
      } satisfies CommandError);
      await pendingToolbarRefresh;
      await flushMicrotasks(12);
      flushSync();

      expect(harness.repoOperationState.isRepoNeedsRecovery(repoId, gen)).toBe(
        true,
      );
      expect(harness.shellDerived.activeRepoNeedsRecovery).toBe(true);
      expect(harness.shellDerived.activeRepoRefreshSuccessSeq).toBe(0);
      expect(harness.shellDerived.canStageWorkingCopyNow).toBe(false);
      expect(
        host
          .findByTestId(fileRoot, 'file-list-stage-all')
          ?.getAttribute('disabled'),
      ).not.toBeNull();

      await actionEffects.onStageAll();
      await expect(
        harness.repoWrite.runStageOrUnstagePaths('stage', [
          'src/composer-race.ts',
        ]),
      ).rejects.toMatchObject({
        code: 'StaleState',
        details: { needsRecovery: true, blockedByRecoveryLock: true },
      });
      expect(stageIpcCount).toBe(1);

      unmount(mountedToolbar);
      unmount(mountedFiles);
      unmount(mountedComposer);
    } finally {
      restoreGlobals();
    }
  });

  it('R5-P1-03：Hunk 拒收建 requiresDiffConfirmation 锁后，后发 Stage 失败合并保留 Diff 确认要求；同版本刷新再次拒收继续阻断，再刷新返回合法新 Diff 后干净解锁', async () => {
    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    try {
      const ClientDiffViewer = await compileClientSvelteComponent<
        Record<string, unknown>
      >('src/components/diff-viewer/DiffViewer.svelte', host.renderer);
      const ClientFileList = await compileClientSvelteComponent<
        Record<string, unknown>
      >('src/components/working-copy/FileList.svelte', host.renderer);
      const ClientToolbar = await compileClientSvelteComponent<
        Record<string, unknown>
      >('src/components/toolbar/Toolbar.svelte', host.renderer);

      const repoId = 'repo-r5-p1-03';
      const entry = makeFileEntry({
        repoPath: 'src/reverse-race.ts',
        indexStatus: 'Unmodified',
        worktreeStatus: 'Modified',
      });
      const snapV4 = makeSnapshot({
        repoId,
        stateVersion: 4,
        indexVersion: 3,
        files: [entry],
      });

      const hunkDiffDeferred = createDeferred<DiffResponse>();
      const stageDeferred = createDeferred<RepoSnapshot>();
      let diffFetchCount = 0;
      let refreshCount = 0;
      let stageIpcCount = 0;

      setIpcTransportAdapter({
        async invoke<T>(command: string): Promise<T> {
          if (command === IPC_COMMANDS.REPO_APPLY_HUNK) {
            throw {
              code: 'StaleState',
              message: 'Hunk stale before apply',
              retryable: true,
              details: null,
              latestStateVersion: 4,
              latestIndexVersion: 3,
            } satisfies CommandError;
          }
          if (command === IPC_COMMANDS.REPO_STAGE_PATHS) {
            stageIpcCount += 1;
            if (stageIpcCount === 1) {
              return (await stageDeferred.promise) as T;
            }
            return makeSnapshot({
              ...snapV4,
              stateVersion: 5,
              indexVersion: 4,
            }) as T;
          }
          return snapV4 as T;
        },
      });

      const harness = createProductionShellTestHarness({
        invokeRefreshRepoSnapshot: async () => {
          refreshCount += 1;
          // #1：Hunk StaleState 补偿刷新接纳 v4；#2：后发 Stage 失败自动补偿失败；#3/#4：两次工具栏手动刷新返回 v4
          if (refreshCount === 2) {
            throw {
              code: 'IoError',
              message: 'Stage compensating refresh failed',
              retryable: true,
              details: null,
            } satisfies CommandError;
          }
          return snapV4;
        },
      });

      const gen = repoStore.selectRepo(repoId);
      repoStore.applySnapshot(snapV4, { generation: gen });
      harness.ui.selectedFilePath = 'src/reverse-race.ts';
      const actionEffects = createShellStageEffects(harness);

      const diffRoot = host.createHostRoot();
      const mountedDiff = mount(ClientDiffViewer, {
        target: diffRoot,
        renderer: host.renderer,
        props: {
          get target() {
            return harness.slotBindings.diffViewerProps.target;
          },
          get fileStatus() {
            return harness.slotBindings.diffViewerProps.fileStatus;
          },
          get selectionGeneration() {
            return harness.slotBindings.diffViewerProps.selectionGeneration;
          },
          get hunkRecoveryBlocked() {
            return harness.slotBindings.diffViewerProps.hunkRecoveryBlocked;
          },
          get hunkRecoveryReason() {
            return harness.slotBindings.diffViewerProps.hunkRecoveryReason;
          },
          get hunkRecoveryRepoId() {
            return harness.slotBindings.diffViewerProps.hunkRecoveryRepoId;
          },
          get hunkDiffConfirmationRequired() {
            return harness.slotBindings.diffViewerProps
              .hunkDiffConfirmationRequired;
          },
          get hunkRecoveryLockSeq() {
            return harness.slotBindings.diffViewerProps.hunkRecoveryLockSeq;
          },
          get refreshSuccessGeneration() {
            return harness.slotBindings.diffViewerProps
              .refreshSuccessGeneration;
          },
          get refreshAttemptGeneration() {
            return harness.slotBindings.diffViewerProps
              .refreshAttemptGeneration;
          },
          enableHunkActions: true,
          fetcher: async (req: DiffRequest) => {
            diffFetchCount += 1;
            if (diffFetchCount === 2) {
              return await hunkDiffDeferred.promise;
            }
            const badRequestId = diffFetchCount === 3;
            return makeTextDiff({
              repoId: req.repoId,
              repoPath: req.repoPath,
              basis: req.basis,
              stateVersion: req.stateVersion,
              indexVersion: req.indexVersion,
              requestId: badRequestId
                ? `req-r5-p1-03-bad-${diffFetchCount}`
                : (req.requestId ?? `req-r5-p1-03-ok-${diffFetchCount}`),
              sourceFingerprint: 'sha256:fp-r5-p1-03',
            });
          },
          onApplyHunk: harness.slotBindings.diffViewerProps.onApplyHunk,
          onRefreshAfterHunk:
            harness.slotBindings.diffViewerProps.onRefreshAfterHunk,
          onHunkFeedback: harness.slotBindings.diffViewerProps.onHunkFeedback,
          onRecoveryBlockChange:
            harness.slotBindings.diffViewerProps.onRecoveryBlockChange,
        },
      });

      const fileRoot = host.createHostRoot();
      const mountedFiles = mount(ClientFileList, {
        target: fileRoot,
        renderer: host.renderer,
        props: {
          get repoId() {
            return harness.slotBindings.fileListProps.repoId;
          },
          get selectionGeneration() {
            return harness.slotBindings.fileListProps.selectionGeneration;
          },
          get files() {
            return harness.slotBindings.fileListProps.files;
          },
          get allowedActions() {
            return harness.slotBindings.fileListProps.allowedActions;
          },
          get isBusy() {
            return harness.slotBindings.fileListProps.isBusy;
          },
          get needsRecovery() {
            return harness.slotBindings.fileListProps.needsRecovery;
          },
          get recoveryReason() {
            return harness.slotBindings.fileListProps.recoveryReason;
          },
          get refreshSuccessGeneration() {
            return harness.slotBindings.fileListProps.refreshSuccessGeneration;
          },
          get stateVersion() {
            return harness.slotBindings.fileListProps.stateVersion;
          },
          get indexVersion() {
            return harness.slotBindings.fileListProps.indexVersion;
          },
          onStagePaths: harness.slotBindings.fileListProps.onStagePaths,
          onStageAll: harness.slotBindings.fileListProps.onStageAll,
          onRequestRefresh: harness.slotBindings.fileListProps.onRequestRefresh,
          onRecoveryBlockChange:
            harness.slotBindings.fileListProps.onRecoveryBlockChange,
        },
      });

      const toolbarRoot = host.createHostRoot();
      const mountedToolbar = mount(ClientToolbar, {
        target: toolbarRoot,
        renderer: host.renderer,
        props: {
          bindNativeMenu: false,
          get snapshot() {
            return harness.slotBindings.toolbarProps.snapshot;
          },
          get selectionEpoch() {
            return harness.slotBindings.toolbarProps.selectionEpoch;
          },
          get repoGeneration() {
            return harness.slotBindings.toolbarProps.repoGeneration;
          },
          get isBusy() {
            return harness.slotBindings.toolbarProps.isBusy;
          },
          get needsRecovery() {
            return harness.slotBindings.toolbarProps.needsRecovery;
          },
          get isWorkingCopyWriteBlocked() {
            return harness.slotBindings.toolbarProps.isWorkingCopyWriteBlocked;
          },
          get isSyncWriteBlocked() {
            return harness.slotBindings.toolbarProps.isSyncWriteBlocked;
          },
          deliveredWaves: APP_SHELL_DELIVERED_WAVES,
          deliveredActionIds: APP_SHELL_DELIVERED_ACTION_IDS,
          onRefreshRepo: harness.slotBindings.toolbarProps.onRefreshRepo,
          onSnapshotUpdated:
            harness.slotBindings.toolbarProps.onSnapshotUpdated,
          onControllerReady:
            harness.slotBindings.toolbarProps.onControllerReady,
        },
      });

      await flushMicrotasks(12);
      flushSync();
      expect(diffFetchCount).toBe(1);

      // 1. 触发 Hunk StaleState -> 补偿刷新接纳 v4 并挂起 Diff #2；同时挂起一次 Stage 请求
      host.dispatchEvent(
        host.findByTestId(diffRoot, 'hunk-action-stage-0')!,
        'click',
      );
      await flushMicrotasks(16);
      expect(refreshCount).toBe(1);
      expect(diffFetchCount).toBe(2);

      const pendingStage = harness.repoWrite
        .runStageOrUnstagePaths('stage', ['src/reverse-race.ts'])
        .catch((err) => err);
      await flushMicrotasks(6);
      expect(stageIpcCount).toBe(1);

      // 2. 先释放 Hunk Diff #2（返回错误 requestId 被拒收）-> 建立 requiresDiffConfirmation: true 的锁
      hunkDiffDeferred.resolve(
        makeTextDiff({
          repoId,
          repoPath: 'src/reverse-race.ts',
          stateVersion: 4,
          indexVersion: 3,
          requestId: 'req-r5-p1-03-hunk-wrong',
          sourceFingerprint: 'sha256:fp-r5-p1-03',
        }),
      );
      await flushMicrotasks(20);
      flushSync();
      const lockSeqAfterHunk =
        harness.repoOperationState.getWorkingCopyRecoveryLockSeq(repoId, gen);
      expect(lockSeqAfterHunk).toBeGreaterThan(0);
      expect(
        harness.repoOperationState.isWorkingCopyDiffConfirmationRequired(
          repoId,
          gen,
        ),
      ).toBe(true);

      // 3. 再释放挂起的 Stage 请求（needsRecovery: true 且自动补偿失败）-> markRepoNeedsRecovery 合并保留 requiresDiffConfirmation
      stageDeferred.reject({
        code: 'IoError',
        message: 'Stage succeeded but post-write rescan failed',
        retryable: true,
        details: {
          needsRecovery: true,
          writeSucceeded: true,
          rescanError: 'stage rescan failed',
        },
        latestStateVersion: 4,
        latestIndexVersion: 3,
      } satisfies CommandError);
      await pendingStage;
      await flushMicrotasks(20);
      flushSync();
      const lockSeqAfterStage =
        harness.repoOperationState.getWorkingCopyRecoveryLockSeq(repoId, gen);
      expect(lockSeqAfterStage).toBeGreaterThan(lockSeqAfterHunk);
      expect(
        harness.repoOperationState.isWorkingCopyDiffConfirmationRequired(
          repoId,
          gen,
        ),
      ).toBe(true);

      // 4. 工具栏 Refresh #1 返回同版本快照且 Diff #3 再次拒收 -> 主壳恢复锁仍有效、Stage All 仍禁用且 0 新增 IPC
      const toolbarCtrl = harness.ui.activeToolbarController!;
      await toolbarCtrl.dispatch('repo.refresh', 'toolbar_button');
      await flushMicrotasks(24);
      flushSync();
      expect(diffFetchCount).toBe(3);
      expect(harness.repoOperationState.isRepoNeedsRecovery(repoId, gen)).toBe(
        true,
      );
      expect(harness.shellDerived.activeRepoNeedsRecovery).toBe(true);
      expect(
        harness.repoOperationState.isWorkingCopyDiffConfirmationRequired(
          repoId,
          gen,
        ),
      ).toBe(true);
      expect(harness.shellDerived.canStageWorkingCopyNow).toBe(false);
      expect(
        host
          .findByTestId(fileRoot, 'file-list-stage-all')
          ?.getAttribute('disabled'),
      ).not.toBeNull();

      await actionEffects.onStageAll();
      expect(stageIpcCount).toBe(1);

      // 5. 再次点击工具栏 Refresh #2 返回合法新 Diff #4 -> 绝不因旧 lockSeq 死锁，干净解除恢复锁并恢复 Stage 能力
      await new Promise((resolve) => setTimeout(resolve, 95));
      await toolbarCtrl.dispatch('repo.refresh', 'toolbar_button');
      await flushMicrotasks(24);
      flushSync();
      expect(diffFetchCount).toBe(4);
      expect(harness.repoOperationState.isRepoNeedsRecovery(repoId, gen)).toBe(
        false,
      );
      expect(harness.shellDerived.activeRepoNeedsRecovery).toBe(false);
      expect(harness.shellDerived.canStageWorkingCopyNow).toBe(true);
      expect(
        host
          .findByTestId(fileRoot, 'file-list-stage-all')
          ?.getAttribute('disabled'),
      ).toBeNull();

      await actionEffects.onStageAll();
      await flushMicrotasks(8);
      expect(stageIpcCount).toBe(2);

      unmount(mountedToolbar);
      unmount(mountedFiles);
      unmount(mountedDiff);
    } finally {
      restoreGlobals();
    }
  });

  it('R5-P1-04：走真实 Tauri SDK 调用链（window.__TAURI_INTERNALS__.invoke）在微窗口内打开 FileDiscardDialog、建恢复锁或 A→B→A 切仓时，Fetch/先 Pull 整合/Push 均 0 原生 IPC、保留 NFF 且回收忙碌态，且最终核验与原生 invoke 零 await 间隔', async () => {
    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const previousInternals = Reflect.get(window, '__TAURI_INTERNALS__');
    let mountedFiles: ReturnType<typeof mount> | null = null;
    let mountedToolbar: ReturnType<typeof mount> | null = null;
    try {
      // 关闭自定义 IPC 适配器，强制走真实 Tauri SDK（@tauri-apps/api/core Channel + invoke -> window.__TAURI_INTERNALS__.invoke）
      setIpcTransportAdapter(null);

      const ClientFileList = await compileClientSvelteComponent<
        Record<string, unknown>
      >('src/components/working-copy/FileList.svelte', host.renderer);
      const ClientToolbar = await compileClientSvelteComponent<
        Record<string, unknown>
      >('src/components/toolbar/Toolbar.svelte', host.renderer);

      const repoA = 'repo-r5-p1-04-a';
      const repoB = 'repo-r5-p1-04-b';
      const entry = makeFileEntry({
        repoPath: 'src/tauri-sync-race.ts',
        indexStatus: 'Unmodified',
        worktreeStatus: 'Modified',
      });
      const snapA = makeSnapshot({
        repoId: repoA,
        stateVersion: 4,
        indexVersion: 3,
        files: [entry],
      });
      const refsA = makeUpstreamRefTree(repoA, 4, snapA.headOid ?? undefined);

      let nextCallbackId = 1;
      const activeCallbacks = new Map<number, (payload: unknown) => void>();
      let unregisteredCallbackCount = 0;
      let tauriFetchCount = 0;
      let tauriPullCount = 0;
      let tauriPushCount = 0;
      let inSameSyncStackAtInvoke: boolean | null = null;
      let sameSyncStackFlag = false;
      let channelGate: ReturnType<typeof createDeferred<void>> | null = null;
      const prepareInvoked = createDeferred<void>();
      const prepareDeferred = createDeferred<PrepareDiscardFilesResponse>();

      Reflect.set(window, '__TAURI_INTERNALS__', {
        transformCallback(cb: (payload: unknown) => void) {
          const id = nextCallbackId;
          nextCallbackId += 1;
          activeCallbacks.set(id, cb);
          return id;
        },
        unregisterCallback(id: number) {
          if (activeCallbacks.delete(id)) {
            unregisteredCallbackCount += 1;
          }
        },
        async invoke(command: string) {
          if (command === IPC_COMMANDS.REPO_PREPARE_DISCARD_FILES) {
            prepareInvoked.resolve();
            return await prepareDeferred.promise;
          }
          if (command === IPC_COMMANDS.REPO_FETCH) {
            inSameSyncStackAtInvoke = sameSyncStackFlag;
            tauriFetchCount += 1;
            return {
              operationId: 'op-tauri-fetch-r5-p1-04',
              snapshot: snapA,
              refs: refsA,
              rejectedNonFastForward: false,
              hasConflicts: false,
              diagnosticOutput: '',
            } satisfies SyncOperationResponse;
          }
          if (command === IPC_COMMANDS.REPO_PULL) {
            tauriPullCount += 1;
            return {
              operationId: 'op-tauri-pull-r5-p1-04',
              snapshot: snapA,
              refs: refsA,
              rejectedNonFastForward: false,
              hasConflicts: false,
              diagnosticOutput: '',
            } satisfies SyncOperationResponse;
          }
          if (command === IPC_COMMANDS.REPO_PUSH) {
            tauriPushCount += 1;
            return {
              operationId: 'op-tauri-push-r5-p1-04',
              snapshot: snapA,
              refs: refsA,
              rejectedNonFastForward: false,
              hasConflicts: false,
              diagnosticOutput: '',
            } satisfies SyncOperationResponse;
          }
          return snapA;
        },
      });

      const harness = createProductionShellTestHarness({
        useRealSyncOperations: true,
        invokeRefreshRepoSnapshot: async () => snapA,
        createSyncChannel: async (channelDeps, params) => {
          if (channelGate !== null) {
            await channelGate.promise;
          }
          // 始终走生产 createSyncOperationChannel -> 真实 @tauri-apps/api/core Channel
          return await createSyncOperationChannel(channelDeps, params);
        },
      });

      const genA1 = repoStore.selectRepo(repoA);
      repoStore.applySnapshot(snapA, { generation: genA1 });
      harness.ui.repoRefs = refsA;
      harness.ui.selectedFilePath = 'src/tauri-sync-race.ts';

      const setNffForSession = (generation: number): void => {
        harness.repoOperationState.setRepoNonFastForwardState(
          repoA,
          true,
          'remote contains newer commits',
          {
            operationId: `sync-push-nff-r5-p1-04-g${generation}`,
            selectionGeneration: generation,
            worktreePath: snapA.worktreePath,
            gitDirPath: snapA.gitDirPath,
            headKind: snapA.headKind,
            branchName: snapA.headBranch,
            headOid: snapA.headOid,
          },
        );
      };
      setNffForSession(genA1);

      const fileRoot = host.createHostRoot();
      mountedFiles = mount(ClientFileList, {
        target: fileRoot,
        renderer: host.renderer,
        props: {
          get repoId() {
            return harness.slotBindings.fileListProps.repoId;
          },
          get selectionGeneration() {
            return harness.slotBindings.fileListProps.selectionGeneration;
          },
          get files() {
            return harness.slotBindings.fileListProps.files;
          },
          get allowedActions() {
            return harness.slotBindings.fileListProps.allowedActions;
          },
          get isBusy() {
            return harness.slotBindings.fileListProps.isBusy;
          },
          get needsRecovery() {
            return harness.slotBindings.fileListProps.needsRecovery;
          },
          get worktreePath() {
            return harness.slotBindings.fileListProps.worktreePath;
          },
          get stateVersion() {
            return harness.slotBindings.fileListProps.stateVersion;
          },
          get indexVersion() {
            return harness.slotBindings.fileListProps.indexVersion;
          },
          onPrepareDiscardFiles:
            harness.slotBindings.fileListProps.onPrepareDiscardFiles,
          onDiscardFiles: harness.slotBindings.fileListProps.onDiscardFiles,
          onDiscardModalOpenChange:
            harness.slotBindings.fileListProps.onDiscardModalOpenChange,
        },
      });

      const toolbarRoot = host.createHostRoot();
      mountedToolbar = mount(ClientToolbar, {
        target: toolbarRoot,
        renderer: host.renderer,
        props: {
          bindNativeMenu: false,
          get snapshot() {
            return harness.slotBindings.toolbarProps.snapshot;
          },
          get selectionEpoch() {
            return harness.slotBindings.toolbarProps.selectionEpoch;
          },
          get repoGeneration() {
            return harness.slotBindings.toolbarProps.repoGeneration;
          },
          get refs() {
            return harness.slotBindings.toolbarProps.refs;
          },
          get upstreamStatus() {
            return harness.slotBindings.toolbarProps.upstreamStatus;
          },
          get syncState() {
            return harness.slotBindings.toolbarProps.syncState;
          },
          get pullStrategy() {
            return harness.slotBindings.toolbarProps.pullStrategy;
          },
          get rejectedNonFastForward() {
            return harness.slotBindings.toolbarProps.rejectedNonFastForward;
          },
          get nonFastForwardDetail() {
            return harness.slotBindings.toolbarProps.nonFastForwardDetail;
          },
          get isBusy() {
            return harness.slotBindings.toolbarProps.isBusy;
          },
          get canFetch() {
            return harness.slotBindings.toolbarProps.canFetch;
          },
          get canPull() {
            return harness.slotBindings.toolbarProps.canPull;
          },
          get canPush() {
            return harness.slotBindings.toolbarProps.canPush;
          },
          get isModalOpen() {
            return harness.slotBindings.toolbarProps.isModalOpen;
          },
          get needsRecovery() {
            return harness.slotBindings.toolbarProps.needsRecovery;
          },
          get isWorkingCopyWriteBlocked() {
            return harness.slotBindings.toolbarProps.isWorkingCopyWriteBlocked;
          },
          get isSyncWriteBlocked() {
            return harness.slotBindings.toolbarProps.isSyncWriteBlocked;
          },
          enableM11cControls: true,
          deliveredWaves: APP_SHELL_DELIVERED_WAVES,
          deliveredActionIds: APP_SHELL_DELIVERED_ACTION_IDS,
          onRefreshRepo: harness.slotBindings.toolbarProps.onRefreshRepo,
          onFetchRepo: harness.slotBindings.toolbarProps.onFetchRepo,
          onPullRepo: harness.slotBindings.toolbarProps.onPullRepo,
          onPushRepo: harness.slotBindings.toolbarProps.onPushRepo,
          onSyncFetch: harness.slotBindings.toolbarProps.onSyncFetch,
          onSyncPull: harness.slotBindings.toolbarProps.onSyncPull,
          onSyncPush: harness.slotBindings.toolbarProps.onSyncPush,
          onRequestPullAfterNff:
            harness.slotBindings.toolbarProps.onRequestPullAfterNff,
          onDismissSyncError:
            harness.slotBindings.toolbarProps.onDismissSyncError,
          onControllerReady:
            harness.slotBindings.toolbarProps.onControllerReady,
        },
      });
      flushSync();

      // 场景 0（冷模块加载微窗口）：在 @tauri-apps/api/core 首次动态加载尚未完成前同步建立恢复锁 -> 0 原生 IPC、保留 NFF、回收忙碌态
      const pendingColdFetchLock = harness.syncOps.runSyncFetch();
      const coldLockSeq = harness.repoOperationState.markRepoNeedsRecovery(
        repoA,
        '冷加载 @tauri-apps/api/core 微窗口内新建恢复锁',
        { scope: 'working_copy', generation: genA1 },
      );
      expect(await pendingColdFetchLock).toBeNull();
      await flushMicrotasks(8);
      expect(tauriFetchCount).toBe(0);
      expect(harness.shellDerived.activePushRejectedNff).toBe(true);
      expect(harness.repoOperationState.isRepoBusyNow(repoA)).toBe(false);
      expect(activeCallbacks.size).toBe(0);
      harness.repoOperationState.clearRepoNeedsRecovery(repoA, {
        scope: 'working_copy',
        generation: genA1,
        lockSeq: coldLockSeq,
      });
      flushSync();

      // 场景 1：通道初始化微窗口内打开真实 FileDiscardDialog -> 释放后「先 Pull 整合」0 原生 IPC、保留 NFF、回收忙碌态与通道
      const row = host.findByTestId(fileRoot, 'file-list-file-row')!;
      host.dispatchEvent(row, 'contextmenu', { clientX: 20, clientY: 30 });
      flushSync();
      host.dispatchEvent(
        host.findByTestId(fileRoot, 'file-menu-action-discard')!,
        'click',
      );
      await prepareInvoked.promise;

      channelGate = createDeferred<void>();
      const pendingPullAfterNff = harness.syncOps.handleRequestPullAfterNff();
      await flushMicrotasks(4);
      expect(harness.repoOperationState.isRepoBusyNow(repoA)).toBe(true);
      expect(harness.shellDerived.activePushRejectedNff).toBe(true);

      prepareDeferred.resolve({
        repoId: repoA,
        stateVersion: 4,
        indexVersion: 3,
        expectedTargets: [
          {
            repoPath: 'src/tauri-sync-race.ts',
            kind: 'RegularFile',
            contentSha256: TEST_SHA256,
            preparationToken: TEST_PREP_TOKEN,
          },
        ],
      });
      await flushMicrotasks(16);
      // 无需 flushSync，FileList 已同步上报打开态，确认 FileDiscardDialog 在通道初始化完成前生效
      expect(harness.ui.fileDiscardDialogOpen).toBe(true);
      flushSync();
      expect(host.findByTestId(fileRoot, 'file-discard-dialog')).not.toBeNull();

      channelGate.resolve();
      channelGate = null;
      await pendingPullAfterNff;
      await flushMicrotasks(8);
      flushSync();

      expect(tauriPullCount).toBe(0);
      expect(harness.shellDerived.activePushRejectedNff).toBe(true);
      expect(
        host.findByTestId(toolbarRoot, 'push-non-fast-forward-notice'),
      ).not.toBeNull();
      expect(harness.repoOperationState.isRepoBusyNow(repoA)).toBe(false);
      expect(harness.shellDerived.isAnyOperationBusy).toBe(false);
      expect(activeCallbacks.size).toBe(0);
      expect(unregisteredCallbackCount).toBeGreaterThanOrEqual(1);

      // 关闭 FileDiscardDialog
      host.dispatchEvent(
        host.findByTestId(fileRoot, 'file-discard-cancel-btn')!,
        'click',
      );
      flushSync();
      expect(harness.ui.fileDiscardDialogOpen).toBe(false);

      // 场景 2：无自定义屏障的真实 Tauri SDK 异步微窗口内建立工作副本恢复锁 -> Fetch 与 Push 均 0 原生 IPC、保留 NFF、回收忙碌态
      const pendingFetchLock = harness.syncOps.runSyncFetch();
      const lockSeqForFetch = harness.repoOperationState.markRepoNeedsRecovery(
        repoA,
        'Tauri Fetch 微窗口内新建恢复锁',
        { scope: 'working_copy', generation: genA1 },
      );
      expect(await pendingFetchLock).toBeNull();
      await flushMicrotasks(8);
      expect(tauriFetchCount).toBe(0);
      expect(harness.shellDerived.activePushRejectedNff).toBe(true);
      expect(harness.repoOperationState.isRepoBusyNow(repoA)).toBe(false);
      expect(activeCallbacks.size).toBe(0);

      harness.repoOperationState.clearRepoNeedsRecovery(repoA, {
        scope: 'working_copy',
        generation: genA1,
        lockSeq: lockSeqForFetch,
      });

      const pendingPushLock = harness.syncOps.runSyncPush();
      const lockSeqForPush = harness.repoOperationState.markRepoNeedsRecovery(
        repoA,
        'Tauri Push 微窗口内新建恢复锁',
        { scope: 'working_copy', generation: genA1 },
      );
      expect(await pendingPushLock).toBeNull();
      await flushMicrotasks(8);
      expect(tauriPushCount).toBe(0);
      expect(harness.shellDerived.activePushRejectedNff).toBe(true);
      expect(harness.repoOperationState.isRepoBusyNow(repoA)).toBe(false);
      expect(activeCallbacks.size).toBe(0);

      harness.repoOperationState.clearRepoNeedsRecovery(repoA, {
        scope: 'working_copy',
        generation: genA1,
        lockSeq: lockSeqForPush,
      });

      // 场景 3：无自定义屏障的真实 Tauri SDK 异步微窗口内发生 A -> B -> A 切仓（代次递增）-> Fetch / 先 Pull 整合 / Push 均 0 原生 IPC、旧代次 NFF 不被清除、忙碌态干净回收
      const pendingFetchSwitch = harness.syncOps.runSyncFetch();
      repoStore.selectRepo(repoB);
      const genA2 = repoStore.selectRepo(repoA);
      expect(await pendingFetchSwitch).toBeNull();
      await flushMicrotasks(8);
      expect(tauriFetchCount).toBe(0);
      expect(
        harness.repoOperationState.getActiveNffEntry(snapA, genA1),
      ).not.toBeNull();
      expect(harness.repoOperationState.isRepoBusyNow(repoA)).toBe(false);
      expect(activeCallbacks.size).toBe(0);

      setNffForSession(genA2);
      const pendingPullSwitch = harness.syncOps.handleRequestPullAfterNff();
      repoStore.selectRepo(repoB);
      const genA3 = repoStore.selectRepo(repoA);
      await pendingPullSwitch;
      await flushMicrotasks(8);
      expect(tauriPullCount).toBe(0);
      expect(
        harness.repoOperationState.getActiveNffEntry(snapA, genA2),
      ).not.toBeNull();
      expect(harness.repoOperationState.isRepoBusyNow(repoA)).toBe(false);
      expect(activeCallbacks.size).toBe(0);

      setNffForSession(genA3);
      const pendingPushSwitch = harness.syncOps.runSyncPush();
      repoStore.selectRepo(repoB);
      const genA4 = repoStore.selectRepo(repoA);
      expect(await pendingPushSwitch).toBeNull();
      await flushMicrotasks(8);
      expect(tauriPushCount).toBe(0);
      expect(
        harness.repoOperationState.getActiveNffEntry(snapA, genA3),
      ).not.toBeNull();
      expect(harness.repoOperationState.isRepoBusyNow(repoA)).toBe(false);
      expect(activeCallbacks.size).toBe(0);

      // 场景 4：正常态且打开 branch-op-dialog 时，验证最终门禁校验与原生 window.__TAURI_INTERNALS__.invoke 处于同一同步调用栈（零 await 间隔）
      const originalSetSyncChannel = harness.repoOperationState.setSyncChannel;
      harness.repoOperationState.setSyncChannel = (rId, binding) => {
        sameSyncStackFlag = true;
        queueMicrotask(() => {
          sameSyncStackFlag = false;
        });
        originalSetSyncChannel(rId, binding);
      };
      harness.ui.branchOpDialog = {
        kind: 'rename',
        repoId: repoA,
        generation: genA4,
        entry: refsA.localBranches[0],
        newName: 'main-renamed',
        touched: false,
        submitting: false,
        error: null,
      };
      flushSync();
      const allowedFetch = await harness.syncOps.runSyncFetch();
      expect(allowedFetch).not.toBeNull();
      expect(tauriFetchCount).toBe(1);
      expect(inSameSyncStackAtInvoke).toBe(true);
      expect(harness.repoOperationState.isRepoBusyNow(repoA)).toBe(false);
      expect(activeCallbacks.size).toBe(0);

      harness.ui.branchOpDialog = null;
    } finally {
      if (mountedToolbar !== null) {
        unmount(mountedToolbar);
      }
      if (mountedFiles !== null) {
        unmount(mountedFiles);
      }
      if (previousInternals === undefined) {
        Reflect.deleteProperty(window, '__TAURI_INTERNALS__');
      } else {
        Reflect.set(window, '__TAURI_INTERNALS__', previousInternals);
      }
      restoreGlobals();
    }
  });
});

describe('12B.3 第 7 轮定点收口回归（R6-P1-01 / R6-P1-02 / R6-P1-03 / R6-P1-04）', () => {
  it('R6-P1-01：完整 App.svelte 下 Stage Hunk 返回前切至 History 卸载 DiffViewer，释放 needsRecovery 后切回并连续拒收 Diff（同版本 v4/i3 与升版 v5/i3），Refresh 后仍阻断且 0 新增 IPC，合法新 Diff 后解锁', async () => {
    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    try {
      const ClientApp = await compileClientSvelteComponent<
        Record<string, unknown>
      >('src/App.svelte', host.renderer);

      for (const refreshMode of ['same_version', 'bumped_v5'] as const) {
        repoStore.reset();
        const repoId = `repo-r6-p1-01-${refreshMode}`;
        const entry = makeFileEntry({
          repoPath: 'src/r6-p1-01.ts',
          indexStatus: 'Unmodified',
          worktreeStatus: 'Modified',
        });
        const snapV4 = makeSnapshot({
          repoId,
          stateVersion: 4,
          indexVersion: 3,
          files: [entry],
        });
        const refreshSnap =
          refreshMode === 'bumped_v5'
            ? makeSnapshot({
                ...snapV4,
                stateVersion: 5,
                indexVersion: 3,
              })
            : snapV4;
        const refsForRefresh = makeUpstreamRefTree(
          repoId,
          refreshSnap.stateVersion,
          refreshSnap.headOid ?? undefined,
        );

        const applyHunkDeferred = createDeferred<RepoSnapshot>();
        let diffFetchCount = 0;
        let applyHunkIpcCount = 0;
        let stagePathsIpcCount = 0;
        let refreshCallCount = 0;

        setIpcTransportAdapter({
          async invoke<T>(
            command: string,
            args?: Record<string, unknown>,
          ): Promise<T> {
            if (command === IPC_COMMANDS.PING) {
              const req = args?.request as { nonce?: string } | undefined;
              return {
                pong: 'pong',
                nonce: req?.nonce ?? '',
                serverTimeMs: Date.now(),
              } as T;
            }
            if (command === IPC_COMMANDS.APP_BOOTSTRAP) {
              return {
                platform: 'macos',
                appVersion: '0.1.0',
                isolatedMode: false,
                thresholds: {
                  maxDiffLines: 10000,
                  maxDiffBytes: 2 * 1024 * 1024,
                  maxLineChars: 4000,
                  chunkLines: 400,
                  chunkBytes: 128 * 1024,
                },
              } as T;
            }
            if (command === IPC_COMMANDS.ACTION_DISPATCH) {
              const actionId = String(args?.actionId ?? '');
              if (actionId === 'ai.secret.status') {
                return { configured: false, activeConfigVersion: 0 } as T;
              }
              if (actionId.startsWith('window.bound_repo_snapshot')) {
                return { bound: false, snapshot: null } as T;
              }
              return { ok: true } as T;
            }
            if (command === IPC_COMMANDS.BOOKMARKS_LIST) {
              return {
                schemaVersion: 1,
                folders: [],
                bookmarks: [],
                recentRepos: [],
              } as T;
            }
            if (command === IPC_COMMANDS.REPO_LIST_REFS) {
              return refsForRefresh as T;
            }
            if (command === IPC_COMMANDS.REPO_LIST_HISTORY) {
              return {
                repoId,
                refName: 'HEAD',
                items: [],
                nextCursor: null,
                hasMore: false,
              } as T;
            }
            if (command === IPC_COMMANDS.REPO_GET_SNAPSHOT) {
              refreshCallCount += 1;
              return refreshSnap as T;
            }
            if (command === IPC_COMMANDS.REPO_GET_DIFF) {
              diffFetchCount += 1;
              const req = args?.request as DiffRequest;
              // #1 初始合法；#2 切回重挂载拒收；#3 工具栏 Refresh #1 拒收；#4 工具栏 Refresh #2 合法
              const useBadReqId = diffFetchCount === 2 || diffFetchCount === 3;
              return makeTextDiff({
                repoId: req.repoId,
                repoPath: req.repoPath,
                basis: req.basis,
                stateVersion: req.stateVersion,
                indexVersion: req.indexVersion,
                requestId: useBadReqId
                  ? `req-r6-p1-01-bad-${diffFetchCount}`
                  : (req.requestId ?? `req-r6-p1-01-ok-${diffFetchCount}`),
                sourceFingerprint: `sha256:fp-r6-p1-01-${req.stateVersion}`,
              }) as T;
            }
            if (command === IPC_COMMANDS.REPO_APPLY_HUNK) {
              applyHunkIpcCount += 1;
              return (await applyHunkDeferred.promise) as T;
            }
            if (command === IPC_COMMANDS.REPO_STAGE_PATHS) {
              stagePathsIpcCount += 1;
              return makeSnapshot({
                ...refreshSnap,
                stateVersion: refreshSnap.stateVersion + 1,
                indexVersion: refreshSnap.indexVersion + 1,
              }) as T;
            }
            return refreshSnap as T;
          },
        });

        const gen = repoStore.selectRepo(repoId);
        repoStore.applySnapshot(snapV4, { generation: gen });

        const appRoot = host.createHostRoot();
        const mountedApp = mount(ClientApp, {
          target: appRoot,
          renderer: host.renderer,
          props: { windowLabel: 'main' },
        });
        await flushMicrotasks(20);
        flushSync();

        // 1. 选中文件加载初始合法 Diff #1
        host.dispatchEvent(
          host.findByTestId(appRoot, 'file-list-file-row')!,
          'click',
        );
        await flushMicrotasks(16);
        flushSync();
        expect(diffFetchCount).toBe(1);
        expect(host.findByTestId(appRoot, 'branch-recovery-banner')).toBeNull();

        // 2. 点击 Stage Hunk 挂起 Hunk IPC，随后在返回前切至 History 卸载 DiffViewer
        host.dispatchEvent(
          host.findByTestId(appRoot, 'hunk-action-stage-0')!,
          'click',
        );
        await flushMicrotasks(8);
        expect(applyHunkIpcCount).toBe(1);

        host.dispatchEvent(
          host.findByTestId(appRoot, 'shell-view-tab-history')!,
          'click',
        );
        await flushMicrotasks(12);
        flushSync();
        expect(host.findByTestId(appRoot, 'diff-viewer-root')).toBeNull();

        // 3. DiffViewer 已卸载时释放 Hunk IPC 返回 needsRecovery: true -> 主壳必须直接建立 requiresDiffConfirmation 锁
        applyHunkDeferred.reject({
          code: 'IoError',
          message: 'Hunk applied but post-write rescan failed while unmounted',
          retryable: true,
          details: {
            needsRecovery: true,
            writeSucceeded: true,
            rescanError: 'post-write rescan failed',
          },
          latestStateVersion: refreshSnap.stateVersion,
          latestIndexVersion: refreshSnap.indexVersion,
        } satisfies CommandError);
        await flushMicrotasks(20);
        flushSync();
        expect(
          host.findByTestId(appRoot, 'branch-recovery-banner'),
        ).not.toBeNull();

        // 4. 切回 Working Copy 重挂载 DiffViewer，重挂载初始 Diff #2 因错误 requestId 被拒收
        host.dispatchEvent(
          host.findByTestId(appRoot, 'shell-view-tab-working-copy')!,
          'click',
        );
        await flushMicrotasks(20);
        flushSync();
        expect(host.findByTestId(appRoot, 'diff-viewer-root')).not.toBeNull();
        expect(diffFetchCount).toBe(2);
        expect(
          host.findByTestId(appRoot, 'branch-recovery-banner'),
        ).not.toBeNull();

        // 5. 点击工具栏 Refresh 接纳快照（同版本 v4/i3 或升版 v5/i3），但新 Diff #3 再次因错误 requestId 被拒收
        await new Promise((resolve) => setTimeout(resolve, 95));
        host.dispatchEvent(
          host.findByTestId(appRoot, 'toolbar-btn-refresh')!,
          'click',
        );
        await flushMicrotasks(24);
        flushSync();
        expect(refreshCallCount).toBe(1);
        expect(repoStore.stateVersion).toBe(refreshSnap.stateVersion);
        expect(diffFetchCount).toBe(3);
        expect(
          host.findByTestId(appRoot, 'branch-recovery-banner'),
        ).not.toBeNull();
        expect(
          host
            .findByTestId(appRoot, 'file-list-stage-all')
            ?.getAttribute('disabled'),
        ).not.toBeNull();

        // 断言 Stage All 按钮与动作分发均为 0 新增 IPC
        host.dispatchEvent(
          host.findByTestId(appRoot, 'file-list-stage-all')!,
          'click',
        );
        await actionsStore.dispatchAction('working_copy.stage_all', {
          focusScope: 'file_list',
          isTextInputFocused: false,
          hasRepo: true,
          hasSelection: true,
          hasStagedChanges: false,
          hasUnstagedChanges: true,
          hasActiveOperation: false,
          hasUpstream: true,
          isBusy: false,
        });
        await flushMicrotasks(8);
        expect(stagePathsIpcCount).toBe(0);

        // 6. 再次点击工具栏 Refresh 并返回合法新 Diff #4 -> 顺利解锁、横幅消失且 Stage All 恢复可用
        await new Promise((resolve) => setTimeout(resolve, 95));
        host.dispatchEvent(
          host.findByTestId(appRoot, 'toolbar-btn-refresh')!,
          'click',
        );
        await flushMicrotasks(24);
        flushSync();
        expect(diffFetchCount).toBe(4);
        expect(host.findByTestId(appRoot, 'branch-recovery-banner')).toBeNull();
        expect(
          host
            .findByTestId(appRoot, 'file-list-stage-all')
            ?.getAttribute('disabled'),
        ).toBeNull();

        host.dispatchEvent(
          host.findByTestId(appRoot, 'file-list-stage-all')!,
          'click',
        );
        await flushMicrotasks(12);
        expect(stagePathsIpcCount).toBe(1);

        unmount(mountedApp);
      }
    } finally {
      restoreGlobals();
    }
  });

  it('R6-P1-02：Hunk 拒收建 Diff 确认锁后，真实 FileList Stage 返回 needsRecovery 且其自动补偿快照成功（覆盖同版本与升版 v5/i3、writeSucceeded true/false）但 Diff 仍拒收，FileList 绝不越权清锁，合法新 Diff 后解锁', async () => {
    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    try {
      const ClientApp = await compileClientSvelteComponent<
        Record<string, unknown>
      >('src/App.svelte', host.renderer);
      const ClientFileList = await compileClientSvelteComponent<
        Record<string, unknown>
      >('src/components/working-copy/FileList.svelte', host.renderer);
      const ClientDiffViewer = await compileClientSvelteComponent<
        Record<string, unknown>
      >('src/components/diff-viewer/DiffViewer.svelte', host.renderer);

      // Part A：完整 App.svelte 覆盖同版本（writeSucceeded: true）与升版 v5/i3（writeSucceeded: false）
      for (const scenario of [
        { mode: 'same_version' as const, writeSucceeded: true },
        { mode: 'bumped_v5' as const, writeSucceeded: false },
      ]) {
        repoStore.reset();
        const repoId = `repo-r6-p1-02-app-${scenario.mode}`;
        const entry = makeFileEntry({
          repoPath: 'src/r6-p1-02.ts',
          indexStatus: 'Unmodified',
          worktreeStatus: 'Modified',
        });
        const snapV4 = makeSnapshot({
          repoId,
          stateVersion: 4,
          indexVersion: 3,
          files: [entry],
        });
        const stageCompSnap =
          scenario.mode === 'bumped_v5'
            ? makeSnapshot({
                ...snapV4,
                stateVersion: 5,
                indexVersion: 3,
              })
            : snapV4;
        const refsSnap = makeUpstreamRefTree(
          repoId,
          stageCompSnap.stateVersion,
          stageCompSnap.headOid ?? undefined,
        );

        const hunkDiffDeferred = createDeferred<DiffResponse>();
        const stageDeferred = createDeferred<RepoSnapshot>();
        let diffFetchCount = 0;
        let refreshCallCount = 0;
        let stagePathsIpcCount = 0;

        setIpcTransportAdapter({
          async invoke<T>(
            command: string,
            args?: Record<string, unknown>,
          ): Promise<T> {
            if (command === IPC_COMMANDS.PING) {
              const req = args?.request as { nonce?: string } | undefined;
              return {
                pong: 'pong',
                nonce: req?.nonce ?? '',
                serverTimeMs: Date.now(),
              } as T;
            }
            if (command === IPC_COMMANDS.APP_BOOTSTRAP) {
              return {
                platform: 'macos',
                appVersion: '0.1.0',
                isolatedMode: false,
                thresholds: {
                  maxDiffLines: 10000,
                  maxDiffBytes: 2 * 1024 * 1024,
                  maxLineChars: 4000,
                  chunkLines: 400,
                  chunkBytes: 128 * 1024,
                },
              } as T;
            }
            if (command === IPC_COMMANDS.ACTION_DISPATCH) {
              const actionId = String(args?.actionId ?? '');
              if (actionId === 'ai.secret.status') {
                return { configured: false, activeConfigVersion: 0 } as T;
              }
              if (actionId.startsWith('window.bound_repo_snapshot')) {
                return { bound: false, snapshot: null } as T;
              }
              return { ok: true } as T;
            }
            if (command === IPC_COMMANDS.BOOKMARKS_LIST) {
              return {
                schemaVersion: 1,
                folders: [],
                bookmarks: [],
                recentRepos: [],
              } as T;
            }
            if (command === IPC_COMMANDS.REPO_LIST_REFS) {
              return refsSnap as T;
            }
            if (command === IPC_COMMANDS.REPO_GET_SNAPSHOT) {
              refreshCallCount += 1;
              // #1 给 Hunk StaleState 补偿刷新返回 v4；#2 及之后返回同版本 v4 或升版 v5
              return (refreshCallCount === 1 ? snapV4 : stageCompSnap) as T;
            }
            if (command === IPC_COMMANDS.REPO_GET_DIFF) {
              diffFetchCount += 1;
              const req = args?.request as DiffRequest;
              if (diffFetchCount === 2) {
                return (await hunkDiffDeferred.promise) as T;
              }
              // #3（Stage 补偿快照成功后重拉的 Diff）继续因错误 requestId 拒收；#4 合法解锁
              const useBadReqId = diffFetchCount === 3;
              return makeTextDiff({
                repoId: req.repoId,
                repoPath: req.repoPath,
                basis: req.basis,
                stateVersion: req.stateVersion,
                indexVersion: req.indexVersion,
                requestId: useBadReqId
                  ? `req-r6-p1-02-bad-${diffFetchCount}`
                  : (req.requestId ?? `req-r6-p1-02-ok-${diffFetchCount}`),
                sourceFingerprint: `sha256:fp-r6-p1-02-${req.stateVersion}`,
              }) as T;
            }
            if (command === IPC_COMMANDS.REPO_APPLY_HUNK) {
              throw {
                code: 'StaleState',
                message: 'Hunk stale before apply',
                retryable: true,
                details: null,
                latestStateVersion: 4,
                latestIndexVersion: 3,
              } satisfies CommandError;
            }
            if (command === IPC_COMMANDS.REPO_STAGE_PATHS) {
              stagePathsIpcCount += 1;
              if (stagePathsIpcCount === 1) {
                return (await stageDeferred.promise) as T;
              }
              return makeSnapshot({
                ...stageCompSnap,
                stateVersion: stageCompSnap.stateVersion + 1,
                indexVersion: stageCompSnap.indexVersion + 1,
              }) as T;
            }
            return stageCompSnap as T;
          },
        });

        const gen = repoStore.selectRepo(repoId);
        repoStore.applySnapshot(snapV4, { generation: gen });

        const appRoot = host.createHostRoot();
        const mountedApp = mount(ClientApp, {
          target: appRoot,
          renderer: host.renderer,
          props: { windowLabel: 'main' },
        });
        await flushMicrotasks(20);
        flushSync();

        // 1. 选中文件加载初始合法 Diff #1
        host.dispatchEvent(
          host.findByTestId(appRoot, 'file-list-file-row')!,
          'click',
        );
        await flushMicrotasks(16);
        flushSync();
        expect(diffFetchCount).toBe(1);

        // 2. 点击 Stage Hunk -> StaleState -> 补偿快照成功并挂起 Diff #2；随后经真实 FileList 点击 Stage All 挂起 Stage 请求
        host.dispatchEvent(
          host.findByTestId(appRoot, 'hunk-action-stage-0')!,
          'click',
        );
        await flushMicrotasks(16);
        flushSync();
        expect(refreshCallCount).toBe(1);
        expect(diffFetchCount).toBe(2);

        host.dispatchEvent(
          host.findByTestId(appRoot, 'file-list-stage-all')!,
          'click',
        );
        await flushMicrotasks(8);
        expect(stagePathsIpcCount).toBe(1);

        // 3. 先释放 Hunk Diff #2（错误 requestId）建立 requiresDiffConfirmation 锁
        hunkDiffDeferred.resolve(
          makeTextDiff({
            repoId,
            repoPath: 'src/r6-p1-02.ts',
            stateVersion: 4,
            indexVersion: 3,
            requestId: 'req-r6-p1-02-hunk-wrong',
            sourceFingerprint: 'sha256:fp-r6-p1-02-4',
          }),
        );
        await flushMicrotasks(20);
        flushSync();
        expect(
          host.findByTestId(appRoot, 'branch-recovery-banner'),
        ).not.toBeNull();

        // 4. 再令 Stage 返回 needsRecovery: true -> FileList 自动补偿刷新快照成功，但重拉 Diff #3 仍拒收
        stageDeferred.reject({
          code: 'IoError',
          message: 'Stage rescan failed after write attempt',
          retryable: true,
          details: {
            needsRecovery: true,
            writeSucceeded: scenario.writeSucceeded,
            rescanError: 'stage post-write rescan failed',
          },
          latestStateVersion: stageCompSnap.stateVersion,
          latestIndexVersion: stageCompSnap.indexVersion,
        } satisfies CommandError);
        await flushMicrotasks(32);
        flushSync();

        expect(refreshCallCount).toBe(2);
        expect(repoStore.stateVersion).toBe(stageCompSnap.stateVersion);
        expect(diffFetchCount).toBe(3);
        // 核心断言：FileList 补偿快照成功绝不能越权解除待确认 Diff 的主壳恢复锁
        expect(
          host.findByTestId(appRoot, 'branch-recovery-banner'),
        ).not.toBeNull();
        expect(
          host
            .findByTestId(appRoot, 'file-list-stage-all')
            ?.getAttribute('disabled'),
        ).not.toBeNull();

        host.dispatchEvent(
          host.findByTestId(appRoot, 'file-list-stage-all')!,
          'click',
        );
        await actionsStore.dispatchAction('working_copy.stage_all', {
          focusScope: 'file_list',
          isTextInputFocused: false,
          hasRepo: true,
          hasSelection: true,
          hasStagedChanges: false,
          hasUnstagedChanges: true,
          hasActiveOperation: false,
          hasUpstream: true,
          isBusy: false,
        });
        await flushMicrotasks(8);
        expect(stagePathsIpcCount).toBe(1);

        // 5. 点击工具栏 Refresh 返回合法新 Diff #4 -> 顺利解锁且可发出新 Stage IPC
        await new Promise((resolve) => setTimeout(resolve, 95));
        host.dispatchEvent(
          host.findByTestId(appRoot, 'toolbar-btn-refresh')!,
          'click',
        );
        await flushMicrotasks(24);
        flushSync();
        expect(diffFetchCount).toBe(4);
        expect(host.findByTestId(appRoot, 'branch-recovery-banner')).toBeNull();
        expect(
          host
            .findByTestId(appRoot, 'file-list-stage-all')
            ?.getAttribute('disabled'),
        ).toBeNull();

        host.dispatchEvent(
          host.findByTestId(appRoot, 'file-list-stage-all')!,
          'click',
        );
        await flushMicrotasks(12);
        expect(stagePathsIpcCount).toBe(2);

        unmount(mountedApp);
      }

      // Part B：真实 FileList + DiffViewer + 主壳装配直接核验 repoOperationState 锁状态与权限边界
      repoStore.reset();
      const repoId = 'repo-r6-p1-02-harness';
      const entry = makeFileEntry({
        repoPath: 'src/r6-p1-02-harness.ts',
        indexStatus: 'Unmodified',
        worktreeStatus: 'Modified',
      });
      const snapV4 = makeSnapshot({
        repoId,
        stateVersion: 4,
        indexVersion: 3,
        files: [entry],
      });
      const snapV5 = makeSnapshot({
        ...snapV4,
        stateVersion: 5,
        indexVersion: 3,
      });

      const hunkDiffDeferred = createDeferred<DiffResponse>();
      const stageDeferred = createDeferred<RepoSnapshot>();
      let diffFetchCount = 0;
      let refreshCount = 0;
      let stageIpcCount = 0;

      setIpcTransportAdapter({
        async invoke<T>(command: string): Promise<T> {
          if (command === IPC_COMMANDS.REPO_APPLY_HUNK) {
            throw {
              code: 'StaleState',
              message: 'Hunk stale state',
              retryable: true,
              details: null,
              latestStateVersion: 4,
              latestIndexVersion: 3,
            } satisfies CommandError;
          }
          if (command === IPC_COMMANDS.REPO_STAGE_PATHS) {
            stageIpcCount += 1;
            if (stageIpcCount === 1) {
              return (await stageDeferred.promise) as T;
            }
            return snapV5 as T;
          }
          return snapV5 as T;
        },
      });

      const harness = createProductionShellTestHarness({
        invokeRefreshRepoSnapshot: async () => {
          refreshCount += 1;
          return refreshCount === 1 ? snapV4 : snapV5;
        },
      });
      const gen = repoStore.selectRepo(repoId);
      repoStore.applySnapshot(snapV4, { generation: gen });
      harness.ui.selectedFilePath = 'src/r6-p1-02-harness.ts';

      const diffRoot = host.createHostRoot();
      const mountedDiff = mount(ClientDiffViewer, {
        target: diffRoot,
        renderer: host.renderer,
        props: {
          get target() {
            return harness.slotBindings.diffViewerProps.target;
          },
          get fileStatus() {
            return harness.slotBindings.diffViewerProps.fileStatus;
          },
          get selectionGeneration() {
            return harness.slotBindings.diffViewerProps.selectionGeneration;
          },
          get hunkRecoveryBlocked() {
            return harness.slotBindings.diffViewerProps.hunkRecoveryBlocked;
          },
          get hunkRecoveryReason() {
            return harness.slotBindings.diffViewerProps.hunkRecoveryReason;
          },
          get hunkRecoveryRepoId() {
            return harness.slotBindings.diffViewerProps.hunkRecoveryRepoId;
          },
          get hunkDiffConfirmationRequired() {
            return harness.slotBindings.diffViewerProps
              .hunkDiffConfirmationRequired;
          },
          get hunkRecoveryLockSeq() {
            return harness.slotBindings.diffViewerProps.hunkRecoveryLockSeq;
          },
          get refreshSuccessGeneration() {
            return harness.slotBindings.diffViewerProps
              .refreshSuccessGeneration;
          },
          get refreshAttemptGeneration() {
            return harness.slotBindings.diffViewerProps
              .refreshAttemptGeneration;
          },
          enableHunkActions: true,
          fetcher: async (req: DiffRequest) => {
            diffFetchCount += 1;
            if (diffFetchCount === 2) {
              return await hunkDiffDeferred.promise;
            }
            const badId = diffFetchCount === 3;
            return makeTextDiff({
              repoId: req.repoId,
              repoPath: req.repoPath,
              basis: req.basis,
              stateVersion: req.stateVersion,
              indexVersion: req.indexVersion,
              requestId: badId
                ? `req-h-bad-${diffFetchCount}`
                : (req.requestId ?? `req-h-ok-${diffFetchCount}`),
              sourceFingerprint: `sha256:fp-r6-p1-02-h-${req.stateVersion}`,
            });
          },
          onApplyHunk: harness.slotBindings.diffViewerProps.onApplyHunk,
          onRefreshAfterHunk:
            harness.slotBindings.diffViewerProps.onRefreshAfterHunk,
          onHunkFeedback: harness.slotBindings.diffViewerProps.onHunkFeedback,
          onRecoveryBlockChange:
            harness.slotBindings.diffViewerProps.onRecoveryBlockChange,
        },
      });

      const fileRoot = host.createHostRoot();
      const mountedFiles = mount(ClientFileList, {
        target: fileRoot,
        renderer: host.renderer,
        props: {
          get repoId() {
            return harness.slotBindings.fileListProps.repoId;
          },
          get selectionGeneration() {
            return harness.slotBindings.fileListProps.selectionGeneration;
          },
          get files() {
            return harness.slotBindings.fileListProps.files;
          },
          get allowedActions() {
            return harness.slotBindings.fileListProps.allowedActions;
          },
          get isBusy() {
            return harness.slotBindings.fileListProps.isBusy;
          },
          get needsRecovery() {
            return harness.slotBindings.fileListProps.needsRecovery;
          },
          get recoveryReason() {
            return harness.slotBindings.fileListProps.recoveryReason;
          },
          get refreshSuccessGeneration() {
            return harness.slotBindings.fileListProps.refreshSuccessGeneration;
          },
          get stateVersion() {
            return harness.slotBindings.fileListProps.stateVersion;
          },
          get indexVersion() {
            return harness.slotBindings.fileListProps.indexVersion;
          },
          onStagePaths: harness.slotBindings.fileListProps.onStagePaths,
          onStageAll: harness.slotBindings.fileListProps.onStageAll,
          onRequestRefresh: harness.slotBindings.fileListProps.onRequestRefresh,
          onRecoveryBlockChange:
            harness.slotBindings.fileListProps.onRecoveryBlockChange,
        },
      });
      await flushMicrotasks(12);
      flushSync();

      host.dispatchEvent(
        host.findByTestId(diffRoot, 'hunk-action-stage-0')!,
        'click',
      );
      await flushMicrotasks(16);
      host.dispatchEvent(
        host.findByTestId(fileRoot, 'file-list-stage-all')!,
        'click',
      );
      await flushMicrotasks(8);

      hunkDiffDeferred.resolve(
        makeTextDiff({
          repoId,
          repoPath: 'src/r6-p1-02-harness.ts',
          stateVersion: 4,
          indexVersion: 3,
          requestId: 'req-h-wrong-2',
          sourceFingerprint: 'sha256:fp-r6-p1-02-h-4',
        }),
      );
      await flushMicrotasks(20);
      flushSync();

      stageDeferred.reject({
        code: 'IoError',
        message: 'Stage uncertain write failure',
        retryable: true,
        details: {
          needsRecovery: true,
          writeSucceeded: false,
          rescanError: 'stage rescan failed',
        },
        latestStateVersion: 5,
        latestIndexVersion: 3,
      } satisfies CommandError);
      await flushMicrotasks(32);
      flushSync();

      expect(harness.repoOperationState.isRepoNeedsRecovery(repoId, gen)).toBe(
        true,
      );
      expect(
        harness.repoOperationState.isWorkingCopyDiffConfirmationRequired(
          repoId,
          gen,
        ),
      ).toBe(true);
      expect(harness.shellDerived.activeRepoNeedsRecovery).toBe(true);
      expect(harness.shellDerived.canStageWorkingCopyNow).toBe(false);
      expect(
        host
          .findByTestId(fileRoot, 'file-list-stage-all')
          ?.getAttribute('disabled'),
      ).not.toBeNull();
      expect(stageIpcCount).toBe(1);

      // 合法新刷新与合法 Diff #4 接纳后顺利解锁
      const refreshedSnap = await harness.repoSnapshot.handleRefreshRepo(repoId);
      harness.repoSnapshot.handleIncomingSnapshot(refreshedSnap!);
      await flushMicrotasks(24);
      flushSync();
      expect(diffFetchCount).toBe(4);
      expect(harness.repoOperationState.isRepoNeedsRecovery(repoId, gen)).toBe(
        false,
      );
      expect(harness.shellDerived.activeRepoNeedsRecovery).toBe(false);
      expect(harness.shellDerived.canStageWorkingCopyNow).toBe(true);

      unmount(mountedFiles);
      unmount(mountedDiff);
    } finally {
      restoreGlobals();
    }
  });

  it('R6-P1-03：跨锁代次（L1→L2）与同仓重挂载场景下，工具栏 Refresh 必须强制发起全新 Diff 请求，释放旧锁或重挂载初始在途 Diff 绝不解除当前锁，仅合法新 Diff 接纳后才解锁', async () => {
    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    try {
      const ClientApp = await compileClientSvelteComponent<
        Record<string, unknown>
      >('src/App.svelte', host.renderer);

      // === 子场景 1：跨锁代次（L1 -> L2）===
      {
        repoStore.reset();
        const repoId = 'repo-r6-p1-03-cross-lock';
        const entry = makeFileEntry({
          repoPath: 'src/r6-p1-03-l1-l2.ts',
          indexStatus: 'Unmodified',
          worktreeStatus: 'Modified',
        });
        const snapV4 = makeSnapshot({
          repoId,
          stateVersion: 4,
          indexVersion: 3,
          files: [entry],
        });
        const refsV4 = makeUpstreamRefTree(
          repoId,
          4,
          snapV4.headOid ?? undefined,
        );

        const hunkDiff2Deferred = createDeferred<DiffResponse>();
        const l1Diff3Deferred = createDeferred<DiffResponse>();
        const l2Diff4Deferred = createDeferred<DiffResponse>();
        const stageDeferred = createDeferred<RepoSnapshot>();
        let diffFetchCount = 0;
        let diff3RequestId = '';
        let diff4RequestId = '';
        let refreshCallCount = 0;
        let stagePathsIpcCount = 0;

        setIpcTransportAdapter({
          async invoke<T>(
            command: string,
            args?: Record<string, unknown>,
          ): Promise<T> {
            if (command === IPC_COMMANDS.PING) {
              const req = args?.request as { nonce?: string } | undefined;
              return {
                pong: 'pong',
                nonce: req?.nonce ?? '',
                serverTimeMs: Date.now(),
              } as T;
            }
            if (command === IPC_COMMANDS.APP_BOOTSTRAP) {
              return {
                platform: 'macos',
                appVersion: '0.1.0',
                isolatedMode: false,
                thresholds: {
                  maxDiffLines: 10000,
                  maxDiffBytes: 2 * 1024 * 1024,
                  maxLineChars: 4000,
                  chunkLines: 400,
                  chunkBytes: 128 * 1024,
                },
              } as T;
            }
            if (command === IPC_COMMANDS.ACTION_DISPATCH) {
              const actionId = String(args?.actionId ?? '');
              if (actionId === 'ai.secret.status') {
                return { configured: false, activeConfigVersion: 0 } as T;
              }
              if (actionId.startsWith('window.bound_repo_snapshot')) {
                return { bound: false, snapshot: null } as T;
              }
              return { ok: true } as T;
            }
            if (command === IPC_COMMANDS.BOOKMARKS_LIST) {
              return {
                schemaVersion: 1,
                folders: [],
                bookmarks: [],
                recentRepos: [],
              } as T;
            }
            if (command === IPC_COMMANDS.REPO_LIST_REFS) {
              return refsV4 as T;
            }
            if (command === IPC_COMMANDS.REPO_GET_SNAPSHOT) {
              refreshCallCount += 1;
              // #1 Hunk StaleState 补偿刷新成功；#2 恢复横幅刷新接纳同版本快照（触发 L1 Diff #3）；
              // #3 Stage 自动补偿刷新失败（升级 L2 锁）；#4 工具栏 Refresh 接纳同版本快照（必须发起 L2 Diff #4）
              if (refreshCallCount === 3) {
                throw {
                  code: 'IoError',
                  message: 'Stage auto recovery refresh failed',
                  retryable: true,
                  details: null,
                } satisfies CommandError;
              }
              return snapV4 as T;
            }
            if (command === IPC_COMMANDS.REPO_GET_DIFF) {
              diffFetchCount += 1;
              const req = args?.request as DiffRequest;
              if (diffFetchCount === 2) {
                return (await hunkDiff2Deferred.promise) as T;
              }
              if (diffFetchCount === 3) {
                diff3RequestId = req.requestId ?? 'req-diff-3';
                return (await l1Diff3Deferred.promise) as T;
              }
              if (diffFetchCount === 4) {
                diff4RequestId = req.requestId ?? 'req-diff-4';
                return (await l2Diff4Deferred.promise) as T;
              }
              return makeTextDiff({
                repoId: req.repoId,
                repoPath: req.repoPath,
                basis: req.basis,
                stateVersion: req.stateVersion,
                indexVersion: req.indexVersion,
                requestId: req.requestId ?? `req-diff-${diffFetchCount}`,
                sourceFingerprint: 'sha256:fp-r6-p1-03-l1-l2',
              }) as T;
            }
            if (command === IPC_COMMANDS.REPO_APPLY_HUNK) {
              throw {
                code: 'StaleState',
                message: 'Hunk stale before apply',
                retryable: true,
                details: null,
                latestStateVersion: 4,
                latestIndexVersion: 3,
              } satisfies CommandError;
            }
            if (command === IPC_COMMANDS.REPO_STAGE_PATHS) {
              stagePathsIpcCount += 1;
              if (stagePathsIpcCount === 1) {
                return (await stageDeferred.promise) as T;
              }
              return makeSnapshot({
                ...snapV4,
                stateVersion: 5,
                indexVersion: 4,
              }) as T;
            }
            return snapV4 as T;
          },
        });

        const gen = repoStore.selectRepo(repoId);
        repoStore.applySnapshot(snapV4, { generation: gen });

        const appRoot = host.createHostRoot();
        const mountedApp = mount(ClientApp, {
          target: appRoot,
          renderer: host.renderer,
          props: { windowLabel: 'main' },
        });
        await flushMicrotasks(20);
        flushSync();

        // 1. 选中文件加载初始 Diff #1
        host.dispatchEvent(
          host.findByTestId(appRoot, 'file-list-file-row')!,
          'click',
        );
        await flushMicrotasks(16);
        flushSync();
        expect(diffFetchCount).toBe(1);

        // 2. Hunk 触发 StaleState 挂起补偿 Diff #2；同时通过 FileList 挂起 Stage 请求
        host.dispatchEvent(
          host.findByTestId(appRoot, 'hunk-action-stage-0')!,
          'click',
        );
        await flushMicrotasks(16);
        flushSync();
        expect(diffFetchCount).toBe(2);

        host.dispatchEvent(
          host.findByTestId(appRoot, 'file-list-stage-all')!,
          'click',
        );
        await flushMicrotasks(8);
        expect(stagePathsIpcCount).toBe(1);

        // 3. 释放 Diff #2（错误 requestId）建立 L1 恢复锁
        hunkDiff2Deferred.resolve(
          makeTextDiff({
            repoId,
            repoPath: 'src/r6-p1-03-l1-l2.ts',
            stateVersion: 4,
            indexVersion: 3,
            requestId: 'req-wrong-diff-2',
            sourceFingerprint: 'sha256:fp-r6-p1-03-l1-l2',
          }),
        );
        await flushMicrotasks(20);
        flushSync();
        expect(
          host.findByTestId(appRoot, 'branch-recovery-banner'),
        ).not.toBeNull();

        // 4. 点击恢复横幅「刷新恢复」接纳同版本快照 -> 挂起归属 L1 的 Diff #3
        host.dispatchEvent(
          host.findByTestId(appRoot, 'branch-recovery-refresh-btn')!,
          'click',
        );
        await flushMicrotasks(20);
        flushSync();
        expect(refreshCallCount).toBe(2);
        expect(diffFetchCount).toBe(3);
        expect(diff3RequestId.length).toBeGreaterThan(0);

        // 5. Stage 返回恢复错误且自动补偿失败 -> 恢复锁升级为 L2
        stageDeferred.reject({
          code: 'IoError',
          message: 'Stage succeeded but rescan failed',
          retryable: true,
          details: {
            needsRecovery: true,
            writeSucceeded: true,
            rescanError: 'stage rescan failed',
          },
          latestStateVersion: 4,
          latestIndexVersion: 3,
        } satisfies CommandError);
        await flushMicrotasks(24);
        flushSync();
        expect(refreshCallCount).toBe(3);
        expect(
          host.findByTestId(appRoot, 'branch-recovery-banner'),
        ).not.toBeNull();

        // 6. 点击工具栏 Refresh 接纳同版本快照 -> 必须发起全新 Diff #4（不得复用 L1 的在途 Diff #3）
        host.dispatchEvent(
          host.findByTestId(appRoot, 'toolbar-btn-refresh')!,
          'click',
        );
        await flushMicrotasks(24);
        flushSync();
        expect(refreshCallCount).toBe(4);
        expect(diffFetchCount).toBe(4);
        expect(diff4RequestId.length).toBeGreaterThan(0);
        expect(diff4RequestId).not.toBe(diff3RequestId);

        // 7. 释放旧锁 L1 发起的在途 Diff #3（返回合法响应）-> 绝不解除 L2 锁，Stage All 仍禁用且 0 新增 IPC
        l1Diff3Deferred.resolve(
          makeTextDiff({
            repoId,
            repoPath: 'src/r6-p1-03-l1-l2.ts',
            stateVersion: 4,
            indexVersion: 3,
            requestId: diff3RequestId,
            sourceFingerprint: 'sha256:fp-r6-p1-03-l1-l2',
          }),
        );
        await flushMicrotasks(24);
        flushSync();
        expect(
          host.findByTestId(appRoot, 'branch-recovery-banner'),
        ).not.toBeNull();
        expect(
          host
            .findByTestId(appRoot, 'file-list-stage-all')
            ?.getAttribute('disabled'),
        ).not.toBeNull();

        host.dispatchEvent(
          host.findByTestId(appRoot, 'file-list-stage-all')!,
          'click',
        );
        await actionsStore.dispatchAction('working_copy.stage_all', {
          focusScope: 'file_list',
          isTextInputFocused: false,
          hasRepo: true,
          hasSelection: true,
          hasStagedChanges: false,
          hasUnstagedChanges: true,
          hasActiveOperation: false,
          hasUpstream: true,
          isBusy: false,
        });
        await flushMicrotasks(8);
        expect(stagePathsIpcCount).toBe(1);

        // 8. 释放归属 L2 的新 Diff #4（合法响应）-> 顺利解除 L2 锁并放行 Stage All
        l2Diff4Deferred.resolve(
          makeTextDiff({
            repoId,
            repoPath: 'src/r6-p1-03-l1-l2.ts',
            stateVersion: 4,
            indexVersion: 3,
            requestId: diff4RequestId,
            sourceFingerprint: 'sha256:fp-r6-p1-03-l1-l2',
          }),
        );
        await flushMicrotasks(24);
        flushSync();
        expect(host.findByTestId(appRoot, 'branch-recovery-banner')).toBeNull();
        expect(
          host
            .findByTestId(appRoot, 'file-list-stage-all')
            ?.getAttribute('disabled'),
        ).toBeNull();

        host.dispatchEvent(
          host.findByTestId(appRoot, 'file-list-stage-all')!,
          'click',
        );
        await flushMicrotasks(12);
        expect(stagePathsIpcCount).toBe(2);

        unmount(mountedApp);
      }

      // === 子场景 2：同仓重挂载初始 Diff 仍在途时点击工具栏 Refresh ===
      {
        repoStore.reset();
        const repoId = 'repo-r6-p1-03-remount';
        const entry = makeFileEntry({
          repoPath: 'src/r6-p1-03-remount.ts',
          indexStatus: 'Unmodified',
          worktreeStatus: 'Modified',
        });
        const snapV4 = makeSnapshot({
          repoId,
          stateVersion: 4,
          indexVersion: 3,
          files: [entry],
        });
        const refsV4 = makeUpstreamRefTree(
          repoId,
          4,
          snapV4.headOid ?? undefined,
        );

        const remountInitialDiffDeferred = createDeferred<DiffResponse>();
        const refreshNewDiffDeferred = createDeferred<DiffResponse>();
        let diffFetchCount = 0;
        let remountDiffReqId = '';
        let refreshDiffReqId = '';
        let stagePathsIpcCount = 0;

        setIpcTransportAdapter({
          async invoke<T>(
            command: string,
            args?: Record<string, unknown>,
          ): Promise<T> {
            if (command === IPC_COMMANDS.PING) {
              const req = args?.request as { nonce?: string } | undefined;
              return {
                pong: 'pong',
                nonce: req?.nonce ?? '',
                serverTimeMs: Date.now(),
              } as T;
            }
            if (command === IPC_COMMANDS.APP_BOOTSTRAP) {
              return {
                platform: 'macos',
                appVersion: '0.1.0',
                isolatedMode: false,
                thresholds: {
                  maxDiffLines: 10000,
                  maxDiffBytes: 2 * 1024 * 1024,
                  maxLineChars: 4000,
                  chunkLines: 400,
                  chunkBytes: 128 * 1024,
                },
              } as T;
            }
            if (command === IPC_COMMANDS.ACTION_DISPATCH) {
              const actionId = String(args?.actionId ?? '');
              if (actionId === 'ai.secret.status') {
                return { configured: false, activeConfigVersion: 0 } as T;
              }
              if (actionId.startsWith('window.bound_repo_snapshot')) {
                return { bound: false, snapshot: null } as T;
              }
              return { ok: true } as T;
            }
            if (command === IPC_COMMANDS.BOOKMARKS_LIST) {
              return {
                schemaVersion: 1,
                folders: [],
                bookmarks: [],
                recentRepos: [],
              } as T;
            }
            if (command === IPC_COMMANDS.REPO_LIST_REFS) {
              return refsV4 as T;
            }
            if (command === IPC_COMMANDS.REPO_LIST_HISTORY) {
              return {
                repoId,
                refName: 'HEAD',
                items: [],
                nextCursor: null,
                hasMore: false,
              } as T;
            }
            if (command === IPC_COMMANDS.REPO_GET_SNAPSHOT) {
              return snapV4 as T;
            }
            if (command === IPC_COMMANDS.REPO_GET_DIFF) {
              diffFetchCount += 1;
              const req = args?.request as DiffRequest;
              if (diffFetchCount === 2) {
                return makeTextDiff({
                  repoId: req.repoId,
                  repoPath: req.repoPath,
                  basis: req.basis,
                  stateVersion: req.stateVersion,
                  indexVersion: req.indexVersion,
                  requestId: 'req-remount-bad-2',
                  sourceFingerprint: 'sha256:fp-r6-p1-03-remount',
                }) as T;
              }
              if (diffFetchCount === 3) {
                remountDiffReqId = req.requestId ?? 'req-remount-3';
                return (await remountInitialDiffDeferred.promise) as T;
              }
              if (diffFetchCount === 4) {
                refreshDiffReqId = req.requestId ?? 'req-remount-4';
                return (await refreshNewDiffDeferred.promise) as T;
              }
              return makeTextDiff({
                repoId: req.repoId,
                repoPath: req.repoPath,
                basis: req.basis,
                stateVersion: req.stateVersion,
                indexVersion: req.indexVersion,
                requestId: req.requestId ?? `req-remount-${diffFetchCount}`,
                sourceFingerprint: 'sha256:fp-r6-p1-03-remount',
              }) as T;
            }
            if (command === IPC_COMMANDS.REPO_APPLY_HUNK) {
              throw {
                code: 'IoError',
                message: 'Hunk applied but rescan failed',
                retryable: true,
                details: {
                  needsRecovery: true,
                  writeSucceeded: true,
                  rescanError: 'post-write rescan failed',
                },
                latestStateVersion: 4,
                latestIndexVersion: 3,
              } satisfies CommandError;
            }
            if (command === IPC_COMMANDS.REPO_STAGE_PATHS) {
              stagePathsIpcCount += 1;
              return makeSnapshot({
                ...snapV4,
                stateVersion: 5,
                indexVersion: 4,
              }) as T;
            }
            return snapV4 as T;
          },
        });

        const gen = repoStore.selectRepo(repoId);
        repoStore.applySnapshot(snapV4, { generation: gen });

        const appRoot = host.createHostRoot();
        const mountedApp = mount(ClientApp, {
          target: appRoot,
          renderer: host.renderer,
          props: { windowLabel: 'main' },
        });
        await flushMicrotasks(20);
        flushSync();

        // 1. 选中文件加载初始 Diff #1 -> 点击 Stage Hunk -> 自动重拉 Diff #2 拒收建 Diff 确认锁
        host.dispatchEvent(
          host.findByTestId(appRoot, 'file-list-file-row')!,
          'click',
        );
        await flushMicrotasks(16);
        flushSync();
        expect(diffFetchCount).toBe(1);

        host.dispatchEvent(
          host.findByTestId(appRoot, 'hunk-action-stage-0')!,
          'click',
        );
        await flushMicrotasks(24);
        flushSync();
        expect(diffFetchCount).toBe(2);
        expect(
          host.findByTestId(appRoot, 'branch-recovery-banner'),
        ).not.toBeNull();

        // 2. 切 History 卸载 DiffViewer -> 切回 Working Copy 重挂载并挂起初始 Diff #3
        host.dispatchEvent(
          host.findByTestId(appRoot, 'shell-view-tab-history')!,
          'click',
        );
        await flushMicrotasks(12);
        flushSync();
        expect(host.findByTestId(appRoot, 'diff-viewer-root')).toBeNull();

        host.dispatchEvent(
          host.findByTestId(appRoot, 'shell-view-tab-working-copy')!,
          'click',
        );
        await flushMicrotasks(16);
        flushSync();
        expect(host.findByTestId(appRoot, 'diff-viewer-root')).not.toBeNull();
        expect(diffFetchCount).toBe(3);
        expect(remountDiffReqId.length).toBeGreaterThan(0);

        // 3. 在重挂载初始 Diff #3 仍在途时点击工具栏 Refresh -> 必须发起新 Diff #4
        host.dispatchEvent(
          host.findByTestId(appRoot, 'toolbar-btn-refresh')!,
          'click',
        );
        await flushMicrotasks(24);
        flushSync();
        expect(diffFetchCount).toBe(4);
        expect(refreshDiffReqId.length).toBeGreaterThan(0);
        expect(refreshDiffReqId).not.toBe(remountDiffReqId);

        // 4. 释放刷新前挂起的初始 Diff #3（合法响应）-> 绝不提前解锁
        remountInitialDiffDeferred.resolve(
          makeTextDiff({
            repoId,
            repoPath: 'src/r6-p1-03-remount.ts',
            stateVersion: 4,
            indexVersion: 3,
            requestId: remountDiffReqId,
            sourceFingerprint: 'sha256:fp-r6-p1-03-remount',
          }),
        );
        await flushMicrotasks(24);
        flushSync();
        expect(
          host.findByTestId(appRoot, 'branch-recovery-banner'),
        ).not.toBeNull();
        expect(
          host
            .findByTestId(appRoot, 'file-list-stage-all')
            ?.getAttribute('disabled'),
        ).not.toBeNull();

        host.dispatchEvent(
          host.findByTestId(appRoot, 'file-list-stage-all')!,
          'click',
        );
        await flushMicrotasks(8);
        expect(stagePathsIpcCount).toBe(0);

        // 5. 释放刷新发起的新 Diff #4（合法响应）-> 顺利解锁
        refreshNewDiffDeferred.resolve(
          makeTextDiff({
            repoId,
            repoPath: 'src/r6-p1-03-remount.ts',
            stateVersion: 4,
            indexVersion: 3,
            requestId: refreshDiffReqId,
            sourceFingerprint: 'sha256:fp-r6-p1-03-remount',
          }),
        );
        await flushMicrotasks(24);
        flushSync();
        expect(host.findByTestId(appRoot, 'branch-recovery-banner')).toBeNull();
        expect(
          host
            .findByTestId(appRoot, 'file-list-stage-all')
            ?.getAttribute('disabled'),
        ).toBeNull();

        host.dispatchEvent(
          host.findByTestId(appRoot, 'file-list-stage-all')!,
          'click',
        );
        await flushMicrotasks(12);
        expect(stagePathsIpcCount).toBe(1);

        unmount(mountedApp);
      }
    } finally {
      restoreGlobals();
    }
  });

  it('R6-P1-04：完整 App.svelte 下 Stage All 失败建普通工作副本锁，点击恢复横幅挂起 A 后点工具栏 Refresh 挂起 B，释放 A 返回同版本快照及引用树再令 B 失败 -> 恢复横幅仍在、activeRepoNeedsRecovery 仍为 true、Stage All 禁用且 0 新增 IPC', async () => {
    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    try {
      const ClientApp = await compileClientSvelteComponent<
        Record<string, unknown>
      >('src/App.svelte', host.renderer);

      // === Part A：完整 App.svelte 端到端复现 ===
      {
        repoStore.reset();
        const repoId = 'repo-r6-p1-04-app';
        const entry = makeFileEntry({
          repoPath: 'src/r6-p1-04.ts',
          indexStatus: 'Unmodified',
          worktreeStatus: 'Modified',
        });
        const snapV4 = makeSnapshot({
          repoId,
          stateVersion: 4,
          indexVersion: 3,
          files: [entry],
        });
        const refsV4 = makeUpstreamRefTree(
          repoId,
          4,
          snapV4.headOid ?? undefined,
        );

        const bannerRefreshADeferred = createDeferred<RepoSnapshot>();
        const toolbarRefreshBDeferred = createDeferred<RepoSnapshot>();
        let snapshotCallCount = 0;
        let stagePathsIpcCount = 0;

        setIpcTransportAdapter({
          async invoke<T>(
            command: string,
            args?: Record<string, unknown>,
          ): Promise<T> {
            if (command === IPC_COMMANDS.PING) {
              const req = args?.request as { nonce?: string } | undefined;
              return {
                pong: 'pong',
                nonce: req?.nonce ?? '',
                serverTimeMs: Date.now(),
              } as T;
            }
            if (command === IPC_COMMANDS.APP_BOOTSTRAP) {
              return {
                platform: 'macos',
                appVersion: '0.1.0',
                isolatedMode: false,
                thresholds: {
                  maxDiffLines: 10000,
                  maxDiffBytes: 2 * 1024 * 1024,
                  maxLineChars: 4000,
                  chunkLines: 400,
                  chunkBytes: 128 * 1024,
                },
              } as T;
            }
            if (command === IPC_COMMANDS.ACTION_DISPATCH) {
              const actionId = String(args?.actionId ?? '');
              if (actionId === 'ai.secret.status') {
                return { configured: false, activeConfigVersion: 0 } as T;
              }
              if (actionId.startsWith('window.bound_repo_snapshot')) {
                return { bound: false, snapshot: null } as T;
              }
              return { ok: true } as T;
            }
            if (command === IPC_COMMANDS.BOOKMARKS_LIST) {
              return {
                schemaVersion: 1,
                folders: [],
                bookmarks: [],
                recentRepos: [],
              } as T;
            }
            if (command === IPC_COMMANDS.REPO_LIST_REFS) {
              return refsV4 as T;
            }
            if (command === IPC_COMMANDS.REPO_GET_SNAPSHOT) {
              snapshotCallCount += 1;
              // #1 Stage All 失败自动补偿失败，建立普通工作副本锁
              if (snapshotCallCount === 1) {
                throw {
                  code: 'IoError',
                  message: 'Stage auto recovery refresh failed',
                  retryable: true,
                  details: null,
                } satisfies CommandError;
              }
              // #2 恢复横幅「刷新恢复」请求 A（挂起）
              if (snapshotCallCount === 2) {
                return (await bannerRefreshADeferred.promise) as T;
              }
              // #3 工具栏 Refresh 请求 B（挂起，最终失败）
              if (snapshotCallCount === 3) {
                return (await toolbarRefreshBDeferred.promise) as T;
              }
              // #4 后续合法手动刷新
              return snapV4 as T;
            }
            if (command === IPC_COMMANDS.REPO_GET_DIFF) {
              const req = args?.request as DiffRequest;
              return makeTextDiff({
                repoId: req.repoId,
                repoPath: req.repoPath,
                basis: req.basis,
                stateVersion: req.stateVersion,
                indexVersion: req.indexVersion,
                requestId: req.requestId ?? 'req-r6-p1-04',
                sourceFingerprint: 'sha256:fp-r6-p1-04',
              }) as T;
            }
            if (command === IPC_COMMANDS.REPO_STAGE_PATHS) {
              stagePathsIpcCount += 1;
              if (stagePathsIpcCount === 1) {
                throw {
                  code: 'IoError',
                  message: 'Stage succeeded but post-write rescan failed',
                  retryable: true,
                  details: {
                    needsRecovery: true,
                    writeSucceeded: true,
                    rescanError: 'post-write rescan failed',
                  },
                  latestStateVersion: 4,
                  latestIndexVersion: 3,
                } satisfies CommandError;
              }
              return makeSnapshot({
                ...snapV4,
                stateVersion: 5,
                indexVersion: 4,
              }) as T;
            }
            return snapV4 as T;
          },
        });

        const gen = repoStore.selectRepo(repoId);
        repoStore.applySnapshot(snapV4, { generation: gen });

        const appRoot = host.createHostRoot();
        const mountedApp = mount(ClientApp, {
          target: appRoot,
          renderer: host.renderer,
          props: { windowLabel: 'main' },
        });
        await flushMicrotasks(20);
        flushSync();

        // 1. 触发 Stage All 失败且自动补偿失败 -> 建立普通工作副本锁
        host.dispatchEvent(
          host.findByTestId(appRoot, 'file-list-stage-all')!,
          'click',
        );
        await flushMicrotasks(24);
        flushSync();
        expect(stagePathsIpcCount).toBe(1);
        expect(snapshotCallCount).toBe(1);
        expect(
          host.findByTestId(appRoot, 'branch-recovery-banner'),
        ).not.toBeNull();
        expect(
          host
            .findByTestId(appRoot, 'file-list-stage-all')
            ?.getAttribute('disabled'),
        ).not.toBeNull();

        // 2. 点击恢复横幅「刷新恢复」挂起请求 A
        host.dispatchEvent(
          host.findByTestId(appRoot, 'branch-recovery-refresh-btn')!,
          'click',
        );
        await flushMicrotasks(8);
        expect(snapshotCallCount).toBe(2);

        // 3. 随后点击工具栏 Refresh 挂起请求 B（替换 reloadToken 并取代 A）
        host.dispatchEvent(
          host.findByTestId(appRoot, 'toolbar-btn-refresh')!,
          'click',
        );
        await flushMicrotasks(8);
        expect(snapshotCallCount).toBe(3);

        // 4. 释放请求 A 返回同版本 v4/i3 快照（未接纳）-> 恢复横幅仍在
        bannerRefreshADeferred.resolve(snapV4);
        await flushMicrotasks(24);
        flushSync();
        expect(
          host.findByTestId(appRoot, 'branch-recovery-banner'),
        ).not.toBeNull();

        // 5. 令请求 B 最终失败 -> 恢复横幅仍在、Stage All 仍禁用且 0 新增 IPC
        toolbarRefreshBDeferred.reject({
          code: 'IoError',
          message: 'Toolbar manual refresh failed',
          retryable: true,
          details: null,
        } satisfies CommandError);
        await flushMicrotasks(24);
        flushSync();

        expect(
          host.findByTestId(appRoot, 'branch-recovery-banner'),
        ).not.toBeNull();
        expect(
          host
            .findByTestId(appRoot, 'file-list-stage-all')
            ?.getAttribute('disabled'),
        ).not.toBeNull();

        host.dispatchEvent(
          host.findByTestId(appRoot, 'file-list-stage-all')!,
          'click',
        );
        await actionsStore.dispatchAction('working_copy.stage_all', {
          focusScope: 'file_list',
          isTextInputFocused: false,
          hasRepo: true,
          hasSelection: true,
          hasStagedChanges: false,
          hasUnstagedChanges: true,
          hasActiveOperation: false,
          hasUpstream: true,
          isBusy: false,
        });
        await flushMicrotasks(8);
        expect(stagePathsIpcCount).toBe(1);

        // 6. 后续正常手动刷新成功 -> 顺利解锁并可再次 Stage All
        await new Promise((resolve) => setTimeout(resolve, 95));
        host.dispatchEvent(
          host.findByTestId(appRoot, 'toolbar-btn-refresh')!,
          'click',
        );
        await flushMicrotasks(24);
        flushSync();
        expect(host.findByTestId(appRoot, 'branch-recovery-banner')).toBeNull();
        expect(
          host
            .findByTestId(appRoot, 'file-list-stage-all')
            ?.getAttribute('disabled'),
        ).toBeNull();

        host.dispatchEvent(
          host.findByTestId(appRoot, 'file-list-stage-all')!,
          'click',
        );
        await flushMicrotasks(12);
        expect(stagePathsIpcCount).toBe(2);

        unmount(mountedApp);
      }

      // === Part B：真实主壳装配显式断言 activeRepoNeedsRecovery 与 recoverRepoAfterBranchRefreshFailure 返回 false ===
      {
        repoStore.reset();
        const repoId = 'repo-r6-p1-04-harness';
        const entry = makeFileEntry({
          repoPath: 'src/r6-p1-04-harness.ts',
          indexStatus: 'Unmodified',
          worktreeStatus: 'Modified',
        });
        const snapV4 = makeSnapshot({
          repoId,
          stateVersion: 4,
          indexVersion: 3,
          files: [entry],
        });
        const refsV4 = makeUpstreamRefTree(
          repoId,
          4,
          snapV4.headOid ?? undefined,
        );

        const bannerADeferred = createDeferred<RepoSnapshot>();
        const toolbarBDeferred = createDeferred<RepoSnapshot>();
        let callSeq = 0;

        setIpcTransportAdapter({
          async invoke<T>(command: string): Promise<T> {
            if (command === IPC_COMMANDS.REPO_LIST_REFS) {
              return refsV4 as T;
            }
            return snapV4 as T;
          },
        });

        const harness = createProductionShellTestHarness({
          useRealRefsLoader: true,
        });
        const aiConfigStub: Pick<
          AppAiConfigController,
          | 'getState'
          | 'evaluateReadiness'
          | 'bootstrap'
          | 'syncRuntimeConfig'
          | 'clearBackendConfig'
          | 'getLastSyncedFingerprint'
        > = {
          getState: () => harness.ui.aiConfigState,
          evaluateReadiness: () => ({ configured: false, reason: '未配置 AI' }),
          bootstrap: async () => ({ ok: true, synced: false, cleared: false }),
          syncRuntimeConfig: async () => false,
          clearBackendConfig: async () => false,
          getLastSyncedFingerprint: () => null,
        };
        const aiCoordinator = createAiActivityCoordinator({
          draft: draftStore,
          activity: harness.activity.controller,
        });
        const realPipeline = createShellRepoPipeline({
          ui: harness.ui,
          derived: harness.shellDerived,
          focusStore: createFocusStore({
            actions: actionsStore,
            deliveredWaves: APP_SHELL_DELIVERED_WAVES,
          }),
          repoOperationState: harness.repoOperationState,
          activityController: harness.activity.controller,
          aiConfigController: aiConfigStub as AppAiConfigController,
          aiActivityCoordinator: aiCoordinator,
          cancelVerticalDrag: () => {},
          loadAndRestoreRepoLayout: async () => {},
          invokeRefreshRepoSnapshot: async () => {
            callSeq += 1;
            if (callSeq === 1) {
              return await bannerADeferred.promise;
            }
            return await toolbarBDeferred.promise;
          },
          sanitizeToolbarError: (err) => err,
          invokeCancelBackendOperation: async () => {},
        });

        try {
          const gen = repoStore.selectRepo(repoId);
          repoStore.applySnapshot(snapV4, { generation: gen });
          harness.repoOperationState.markRepoNeedsRecovery(
            repoId,
            'Stage All 写后重扫失败',
            { scope: 'working_copy', generation: gen },
          );
          expect(harness.shellDerived.activeRepoNeedsRecovery).toBe(true);

          const pendingBannerRecover =
            realPipeline.recoverRepoAfterBranchRefreshFailure(repoId);
          await flushMicrotasks(6);
          const pendingToolbarRefresh = realPipeline
            .handleRefreshRepo(repoId)
            .catch((err) => err);
          await flushMicrotasks(6);

          bannerADeferred.resolve(snapV4);
          expect(await pendingBannerRecover).toBe(false);

          toolbarBDeferred.reject({
            code: 'IoError',
            message: 'Toolbar refresh B failed',
            retryable: true,
            details: null,
          } satisfies CommandError);
          await pendingToolbarRefresh;
          await flushMicrotasks(12);

          expect(harness.shellDerived.activeRepoNeedsRecovery).toBe(true);
          expect(
            harness.repoOperationState.isRepoNeedsRecovery(repoId, gen),
          ).toBe(true);
          expect(harness.shellDerived.canStageWorkingCopyNow).toBe(false);
        } finally {
          aiCoordinator.dispose();
        }
      }
    } finally {
      restoreGlobals();
    }
  });
});

describe('12B.3 第 8 轮单点收口回归（R6-P1-03 自动补偿路径 A 与路径 B）', () => {
  it('R6-P1-03 路径 A：完整 App.svelte 下自动补偿挂起 Diff #2 期间点击工具栏 Refresh（覆盖同版本 v4/i3、v4/i3→v5/i4、升版 v5/i3→v6/i4 与 v5/i4→v5/i4），必须发起独立 Diff #3、释放旧 Diff #2 绝不解锁且 Stage All 禁用 0 IPC，仅释放合法 Diff #3 后才解锁；主壳同时校验 confirmedRefreshSeq', async () => {
    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    try {
      const ClientApp = await compileClientSvelteComponent<
        Record<string, unknown>
      >('src/App.svelte', host.renderer);

      const twoHunkLines = [
        makeLine('Context', 'const a = 1;', 1, 1, 'hunk-0'),
        makeLine('Deletion', 'const b = 2;', 2, null, 'hunk-0'),
        makeLine('Addition', 'const b = 20;', null, 2, 'hunk-0'),
        makeLine('Context', 'const c = 3;', 3, 3, 'hunk-1'),
        makeLine('Deletion', 'const d = 4;', 4, null, 'hunk-1'),
        makeLine('Addition', 'const d = 40;', null, 4, 'hunk-1'),
      ];
      const remainingSecondHunkLines = [
        makeLine('Context', 'const c = 3;', 3, 3, 'hunk-0'),
        makeLine('Deletion', 'const d = 4;', 4, null, 'hunk-0'),
        makeLine('Addition', 'const d = 40;', null, 4, 'hunk-0'),
      ];

      const scenarios: ReadonlyArray<{
        readonly name: string;
        readonly repoId: string;
        readonly repoPath: string;
        readonly autoSnapVersion: { readonly state: number; readonly index: number };
        readonly manualSnapVersion: { readonly state: number; readonly index: number };
      }> = [
        {
          name: '同版本 v4/i3 -> 工具栏同版本 v4/i3',
          repoId: 'repo-r6-p1-03-path-a-same',
          repoPath: 'src/r6-p1-03-path-a-same.ts',
          autoSnapVersion: { state: 4, index: 3 },
          manualSnapVersion: { state: 4, index: 3 },
        },
        {
          name: '同版本 v4/i3 -> 工具栏升版 v5/i4',
          repoId: 'repo-r6-p1-03-path-a-same-to-upgrade',
          repoPath: 'src/r6-p1-03-path-a-same-to-upgrade.ts',
          autoSnapVersion: { state: 4, index: 3 },
          manualSnapVersion: { state: 5, index: 4 },
        },
        {
          name: '自动补偿升版 v5/i3 -> 工具栏升版 v6/i4',
          repoId: 'repo-r6-p1-03-path-a-upgrade',
          repoPath: 'src/r6-p1-03-path-a-upgrade.ts',
          autoSnapVersion: { state: 5, index: 3 },
          manualSnapVersion: { state: 6, index: 4 },
        },
        {
          name: '自动补偿升版 v5/i4 -> 工具栏同版本 v5/i4',
          repoId: 'repo-r6-p1-03-path-a-v5i4',
          repoPath: 'src/r6-p1-03-path-a-v5i4.ts',
          autoSnapVersion: { state: 5, index: 4 },
          manualSnapVersion: { state: 5, index: 4 },
        },
      ];

      for (const scenario of scenarios) {
        repoStore.reset();
        const entry = makeFileEntry({
          repoPath: scenario.repoPath,
          indexStatus: 'Unmodified',
          worktreeStatus: 'Modified',
        });
        const snapV4 = makeSnapshot({
          repoId: scenario.repoId,
          stateVersion: 4,
          indexVersion: 3,
          files: [entry],
        });
        const autoSnap = makeSnapshot({
          repoId: scenario.repoId,
          stateVersion: scenario.autoSnapVersion.state,
          indexVersion: scenario.autoSnapVersion.index,
          files: [
            makeFileEntry({
              repoPath: scenario.repoPath,
              indexStatus: 'Modified',
              worktreeStatus: 'Modified',
            }),
          ],
        });
        const manualSnap = makeSnapshot({
          repoId: scenario.repoId,
          stateVersion: scenario.manualSnapVersion.state,
          indexVersion: scenario.manualSnapVersion.index,
          files: [
            makeFileEntry({
              repoPath: scenario.repoPath,
              indexStatus: 'Modified',
              worktreeStatus: 'Modified',
            }),
          ],
        });
        const refs = makeUpstreamRefTree(
          scenario.repoId,
          manualSnap.stateVersion,
          snapV4.headOid ?? undefined,
        );

        const autoDiff2Deferred = createDeferred<DiffResponse>();
        const manualDiff3Deferred = createDeferred<DiffResponse>();
        let snapshotCallCount = 0;
        let diffFetchCount = 0;
        let diff2RequestId = '';
        let diff3RequestId = '';
        let diff3ReqVersion: { state: number; index: number } | null = null;
        let stagePathsIpcCount = 0;

        setIpcTransportAdapter({
          async invoke<T>(
            command: string,
            args?: Record<string, unknown>,
          ): Promise<T> {
            if (command === IPC_COMMANDS.PING) {
              const req = args?.request as { nonce?: string } | undefined;
              return {
                pong: 'pong',
                nonce: req?.nonce ?? '',
                serverTimeMs: Date.now(),
              } as T;
            }
            if (command === IPC_COMMANDS.APP_BOOTSTRAP) {
              return {
                platform: 'macos',
                appVersion: '0.1.0',
                isolatedMode: false,
                thresholds: {
                  maxDiffLines: 10000,
                  maxDiffBytes: 2 * 1024 * 1024,
                  maxLineChars: 4000,
                  chunkLines: 400,
                  chunkBytes: 128 * 1024,
                },
              } as T;
            }
            if (command === IPC_COMMANDS.ACTION_DISPATCH) {
              const actionId = String(args?.actionId ?? '');
              if (actionId === 'ai.secret.status') {
                return { configured: false, activeConfigVersion: 0 } as T;
              }
              if (actionId.startsWith('window.bound_repo_snapshot')) {
                return { bound: false, snapshot: null } as T;
              }
              return { ok: true } as T;
            }
            if (command === IPC_COMMANDS.BOOKMARKS_LIST) {
              return {
                schemaVersion: 1,
                folders: [],
                bookmarks: [],
                recentRepos: [],
              } as T;
            }
            if (command === IPC_COMMANDS.REPO_LIST_REFS) {
              return refs as T;
            }
            if (command === IPC_COMMANDS.REPO_GET_SNAPSHOT) {
              snapshotCallCount += 1;
              // #1 自动补偿快照；#2 工具栏 Refresh 快照
              if (snapshotCallCount === 1) {
                return autoSnap as T;
              }
              return manualSnap as T;
            }
            if (command === IPC_COMMANDS.REPO_GET_DIFF) {
              diffFetchCount += 1;
              const req = args?.request as DiffRequest;
              if (diffFetchCount === 1) {
                return makeTextDiff({
                  repoId: req.repoId,
                  repoPath: req.repoPath,
                  basis: req.basis,
                  stateVersion: req.stateVersion,
                  indexVersion: req.indexVersion,
                  requestId: req.requestId ?? 'req-path-a-1',
                  sourceFingerprint: `sha256:fp-${scenario.repoId}-init`,
                  lines: twoHunkLines,
                }) as T;
              }
              if (diffFetchCount === 2) {
                diff2RequestId = req.requestId ?? 'req-path-a-2';
                return (await autoDiff2Deferred.promise) as T;
              }
              if (diffFetchCount === 3) {
                diff3RequestId = req.requestId ?? 'req-path-a-3';
                diff3ReqVersion = {
                  state: req.stateVersion,
                  index: req.indexVersion,
                };
                return (await manualDiff3Deferred.promise) as T;
              }
              return makeTextDiff({
                repoId: req.repoId,
                repoPath: req.repoPath,
                basis: req.basis,
                stateVersion: req.stateVersion,
                indexVersion: req.indexVersion,
                requestId: req.requestId ?? `req-path-a-${diffFetchCount}`,
                sourceFingerprint: `sha256:fp-${scenario.repoId}-extra`,
                lines: remainingSecondHunkLines,
              }) as T;
            }
            if (command === IPC_COMMANDS.REPO_APPLY_HUNK) {
              throw {
                code: 'IoError',
                message: `Hunk applied but post-write rescan failed (${scenario.name})`,
                retryable: true,
                details: {
                  needsRecovery: true,
                  writeSucceeded: true,
                  rescanError: 'post-write rescan failed',
                },
                latestStateVersion: scenario.autoSnapVersion.state,
                latestIndexVersion: scenario.autoSnapVersion.index,
              } satisfies CommandError;
            }
            if (command === IPC_COMMANDS.REPO_STAGE_PATHS) {
              stagePathsIpcCount += 1;
              return makeSnapshot({
                ...manualSnap,
                stateVersion: manualSnap.stateVersion + 1,
                indexVersion: manualSnap.indexVersion + 1,
              }) as T;
            }
            return manualSnap as T;
          },
        });

        const gen = repoStore.selectRepo(scenario.repoId);
        repoStore.applySnapshot(snapV4, { generation: gen });

        const appRoot = host.createHostRoot();
        const mountedApp = mount(ClientApp, {
          target: appRoot,
          renderer: host.renderer,
          props: { windowLabel: 'main' },
        });
        await flushMicrotasks(20);
        flushSync();

        // 1. 选中含两个 Hunk 的文件并加载初始 Diff #1
        host.dispatchEvent(
          host.findByTestId(appRoot, 'file-list-file-row')!,
          'click',
        );
        await flushMicrotasks(16);
        flushSync();
        expect(diffFetchCount).toBe(1);
        expect(host.findByTestId(appRoot, 'hunk-action-stage-0')).not.toBeNull();
        expect(host.findByTestId(appRoot, 'hunk-action-stage-1')).not.toBeNull();

        // 2. 点击 Stage Hunk 返回 needsRecovery: true -> 自动补偿接纳快照并挂起 Diff #2（无多余请求）
        host.dispatchEvent(
          host.findByTestId(appRoot, 'hunk-action-stage-0')!,
          'click',
        );
        await flushMicrotasks(24);
        flushSync();
        expect(snapshotCallCount).toBe(1);
        expect(diffFetchCount).toBe(2);
        expect(diff2RequestId.length).toBeGreaterThan(0);
        expect(
          host.findByTestId(appRoot, 'branch-recovery-banner'),
        ).not.toBeNull();
        expect(
          host
            .findByTestId(appRoot, 'file-list-stage-all')
            ?.getAttribute('disabled'),
        ).not.toBeNull();

        // 3. 在自动补偿 Diff #2 仍在途时点击工具栏 Refresh -> 必须推进快照并发起独立 Diff #3
        host.dispatchEvent(
          host.findByTestId(appRoot, 'toolbar-btn-refresh')!,
          'click',
        );
        await flushMicrotasks(24);
        flushSync();
        expect(snapshotCallCount).toBe(2);
        expect(diffFetchCount).toBe(3);
        expect(diff3RequestId.length).toBeGreaterThan(0);
        expect(diff3RequestId).not.toBe(diff2RequestId);
        expect(diff3ReqVersion).toEqual(scenario.manualSnapVersion);

        // 4. 释放自动补偿旧 Diff #2（返回合法响应）-> 绝不得清除恢复横幅或放行 Stage All（0 新增 IPC）
        autoDiff2Deferred.resolve(
          makeTextDiff({
            repoId: scenario.repoId,
            repoPath: scenario.repoPath,
            basis: 'Unstaged',
            stateVersion: scenario.autoSnapVersion.state,
            indexVersion: scenario.autoSnapVersion.index,
            requestId: diff2RequestId,
            sourceFingerprint: `sha256:fp-${scenario.repoId}-auto2`,
            lines: remainingSecondHunkLines,
          }),
        );
        await flushMicrotasks(24);
        flushSync();
        expect(
          host.findByTestId(appRoot, 'branch-recovery-banner'),
        ).not.toBeNull();
        expect(
          host
            .findByTestId(appRoot, 'file-list-stage-all')
            ?.getAttribute('disabled'),
        ).not.toBeNull();

        host.dispatchEvent(
          host.findByTestId(appRoot, 'file-list-stage-all')!,
          'click',
        );
        await actionsStore.dispatchAction('working_copy.stage_all', {
          focusScope: 'file_list',
          isTextInputFocused: false,
          hasRepo: true,
          hasSelection: true,
          hasStagedChanges: true,
          hasUnstagedChanges: true,
          hasActiveOperation: false,
          hasUpstream: true,
          isBusy: false,
        });
        await flushMicrotasks(8);
        expect(stagePathsIpcCount).toBe(0);

        // 5. 释放绑定最新 refreshSeq 的新 Diff #3（合法响应）-> 顺利解锁并放行 Stage All
        manualDiff3Deferred.resolve(
          makeTextDiff({
            repoId: scenario.repoId,
            repoPath: scenario.repoPath,
            basis: 'Unstaged',
            stateVersion: scenario.manualSnapVersion.state,
            indexVersion: scenario.manualSnapVersion.index,
            requestId: diff3RequestId,
            sourceFingerprint: `sha256:fp-${scenario.repoId}-manual3`,
            lines: remainingSecondHunkLines,
          }),
        );
        await flushMicrotasks(24);
        flushSync();
        expect(host.findByTestId(appRoot, 'branch-recovery-banner')).toBeNull();
        expect(
          host
            .findByTestId(appRoot, 'file-list-stage-all')
            ?.getAttribute('disabled'),
        ).toBeNull();

        host.dispatchEvent(
          host.findByTestId(appRoot, 'file-list-stage-all')!,
          'click',
        );
        await flushMicrotasks(12);
        expect(stagePathsIpcCount).toBe(1);

        unmount(mountedApp);
      }

      // === 附加主壳直测：clearRepoNeedsRecovery 接受 diffConfirmed: true 时严检 confirmedRefreshSeq（缺失或过期拒清）===
      {
        repoStore.reset();
        const opState = createRepoOperationState();
        const repoId = 'repo-r6-p1-03-refresh-seq-guard';
        const gen = repoStore.selectRepo(repoId);
        const lockSeq = opState.markRepoNeedsRecovery(
          repoId,
          'Hunk 写后重扫失败待 Diff 确认',
          {
            scope: 'working_copy',
            generation: gen,
            requiresDiffConfirmation: true,
          },
        );
        const seq1 = opState.recordRepoRefreshAccepted(repoId, gen, {
          minLockSeq: lockSeq,
        });
        const seq2 = opState.recordRepoRefreshAccepted(repoId, gen, {
          minLockSeq: lockSeq,
        });
        expect(seq1).toBe(1);
        expect(seq2).toBe(2);

        // 缺失 confirmedRefreshSeq -> 拒清
        expect(
          opState.clearRepoNeedsRecovery(repoId, {
            scope: 'working_copy',
            generation: gen,
            lockSeq,
            diffConfirmed: true,
            requireSnapshotRefreshConfirmed: true,
          }),
        ).toBe(false);
        expect(opState.isRepoNeedsRecovery(repoId, gen)).toBe(true);

        // 过期 confirmedRefreshSeq（1 < 2）-> 拒清
        expect(
          opState.clearRepoNeedsRecovery(repoId, {
            scope: 'working_copy',
            generation: gen,
            lockSeq,
            diffConfirmed: true,
            confirmedRefreshSeq: seq1,
            requireSnapshotRefreshConfirmed: true,
          }),
        ).toBe(false);
        expect(opState.isRepoNeedsRecovery(repoId, gen)).toBe(true);

        // 匹配最新 confirmedRefreshSeq（2 >= 2）-> 允许清锁
        expect(
          opState.clearRepoNeedsRecovery(repoId, {
            scope: 'working_copy',
            generation: gen,
            lockSeq,
            diffConfirmed: true,
            confirmedRefreshSeq: seq2,
            requireSnapshotRefreshConfirmed: true,
          }),
        ).toBe(true);
        expect(opState.isRepoNeedsRecovery(repoId, gen)).toBe(false);
      }
    } finally {
      restoreGlobals();
    }
  });

  it('R6-P1-03 路径 B：完整 App.svelte 下 Stage Hunk 挂起期间切 Staged→Unstaged 及切文件挂起建锁前普通 Diff #3，Hunk 返回恢复错误后自动补偿必须强制发起新 Diff #4、释放旧 Diff #3 绝不解锁且 Stage All 禁用 0 IPC，仅释放合法 Diff #4 后才解锁', async () => {
    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    try {
      const ClientApp = await compileClientSvelteComponent<
        Record<string, unknown>
      >('src/App.svelte', host.renderer);

      // === 变体 B-1：Stage Hunk 挂起期间切至 Staged 再切回 Unstaged，挂起建锁前普通 Diff #3 ===
      {
        repoStore.reset();
        const repoId = 'repo-r6-p1-03-path-b-basis';
        const repoPath = 'src/r6-p1-03-path-b-basis.ts';
        const entry = makeFileEntry({
          repoPath,
          indexStatus: 'Modified',
          worktreeStatus: 'Modified',
        });
        const snapV4 = makeSnapshot({
          repoId,
          stateVersion: 4,
          indexVersion: 3,
          files: [entry],
        });
        const refsV4 = makeUpstreamRefTree(
          repoId,
          4,
          snapV4.headOid ?? undefined,
        );

        const applyHunkDeferred = createDeferred<RepoSnapshot>();
        const preLockNormalDiff3Deferred = createDeferred<DiffResponse>();
        const autoRecoveryDiff4Deferred = createDeferred<DiffResponse>();
        let diffFetchCount = 0;
        let diff3RequestId = '';
        let diff4RequestId = '';
        let snapshotCallCount = 0;
        let stagePathsIpcCount = 0;

        setIpcTransportAdapter({
          async invoke<T>(
            command: string,
            args?: Record<string, unknown>,
          ): Promise<T> {
            if (command === IPC_COMMANDS.PING) {
              const req = args?.request as { nonce?: string } | undefined;
              return {
                pong: 'pong',
                nonce: req?.nonce ?? '',
                serverTimeMs: Date.now(),
              } as T;
            }
            if (command === IPC_COMMANDS.APP_BOOTSTRAP) {
              return {
                platform: 'macos',
                appVersion: '0.1.0',
                isolatedMode: false,
                thresholds: {
                  maxDiffLines: 10000,
                  maxDiffBytes: 2 * 1024 * 1024,
                  maxLineChars: 4000,
                  chunkLines: 400,
                  chunkBytes: 128 * 1024,
                },
              } as T;
            }
            if (command === IPC_COMMANDS.ACTION_DISPATCH) {
              const actionId = String(args?.actionId ?? '');
              if (actionId === 'ai.secret.status') {
                return { configured: false, activeConfigVersion: 0 } as T;
              }
              if (actionId.startsWith('window.bound_repo_snapshot')) {
                return { bound: false, snapshot: null } as T;
              }
              return { ok: true } as T;
            }
            if (command === IPC_COMMANDS.BOOKMARKS_LIST) {
              return {
                schemaVersion: 1,
                folders: [],
                bookmarks: [],
                recentRepos: [],
              } as T;
            }
            if (command === IPC_COMMANDS.REPO_LIST_REFS) {
              return refsV4 as T;
            }
            if (command === IPC_COMMANDS.REPO_GET_SNAPSHOT) {
              snapshotCallCount += 1;
              return snapV4 as T;
            }
            if (command === IPC_COMMANDS.REPO_GET_DIFF) {
              diffFetchCount += 1;
              const req = args?.request as DiffRequest;
              // #1 初始 Unstaged Diff；#2 切至 Staged Diff；#3 切回 Unstaged 挂起的建锁前普通 Diff；#4 自动补偿强制发起的新绑定 Diff
              if (diffFetchCount === 3) {
                diff3RequestId = req.requestId ?? 'req-path-b1-3';
                return (await preLockNormalDiff3Deferred.promise) as T;
              }
              if (diffFetchCount === 4) {
                diff4RequestId = req.requestId ?? 'req-path-b1-4';
                return (await autoRecoveryDiff4Deferred.promise) as T;
              }
              return makeTextDiff({
                repoId: req.repoId,
                repoPath: req.repoPath,
                basis: req.basis,
                stateVersion: req.stateVersion,
                indexVersion: req.indexVersion,
                requestId: req.requestId ?? `req-path-b1-${diffFetchCount}`,
                sourceFingerprint: `sha256:fp-path-b1-${diffFetchCount}`,
              }) as T;
            }
            if (command === IPC_COMMANDS.REPO_APPLY_HUNK) {
              return (await applyHunkDeferred.promise) as T;
            }
            if (command === IPC_COMMANDS.REPO_STAGE_PATHS) {
              stagePathsIpcCount += 1;
              return makeSnapshot({
                ...snapV4,
                stateVersion: 5,
                indexVersion: 4,
              }) as T;
            }
            return snapV4 as T;
          },
        });

        const gen = repoStore.selectRepo(repoId);
        repoStore.applySnapshot(snapV4, { generation: gen });

        const appRoot = host.createHostRoot();
        const mountedApp = mount(ClientApp, {
          target: appRoot,
          renderer: host.renderer,
          props: { windowLabel: 'main' },
        });
        await flushMicrotasks(20);
        flushSync();

        // 1. 选中文件加载初始 Diff #1
        host.dispatchEvent(
          host.findByTestId(appRoot, 'file-list-file-row')!,
          'click',
        );
        await flushMicrotasks(16);
        flushSync();
        expect(diffFetchCount).toBe(1);

        // 2. 点击 Stage Hunk 挂起写请求
        host.dispatchEvent(
          host.findByTestId(appRoot, 'hunk-action-stage-0')!,
          'click',
        );
        await flushMicrotasks(8);
        flushSync();

        // 3. 在 Hunk 写请求返回前，先切至 Staged（Diff #2）再切回 Unstaged，挂起建锁前普通 Diff #3
        host.dispatchEvent(
          host.findByTestId(appRoot, 'diff-basis-staged')!,
          'click',
        );
        await flushMicrotasks(16);
        flushSync();
        expect(diffFetchCount).toBe(2);

        host.dispatchEvent(
          host.findByTestId(appRoot, 'diff-basis-unstaged')!,
          'click',
        );
        await flushMicrotasks(12);
        flushSync();
        expect(diffFetchCount).toBe(3);
        expect(diff3RequestId.length).toBeGreaterThan(0);

        // 4. 释放 Hunk 请求抛出恢复错误 -> 自动补偿接纳同版本快照，且必须强制发起全新 Diff #4（不得复用 Diff #3）
        applyHunkDeferred.reject({
          code: 'IoError',
          message: 'Hunk applied but rescan failed (path B basis)',
          retryable: true,
          details: {
            needsRecovery: true,
            writeSucceeded: true,
            rescanError: 'post-write rescan failed',
          },
          latestStateVersion: 4,
          latestIndexVersion: 3,
        } satisfies CommandError);
        await flushMicrotasks(24);
        flushSync();
        expect(snapshotCallCount).toBe(1);
        expect(diffFetchCount).toBe(4);
        expect(diff4RequestId.length).toBeGreaterThan(0);
        expect(diff4RequestId).not.toBe(diff3RequestId);
        expect(
          host.findByTestId(appRoot, 'branch-recovery-banner'),
        ).not.toBeNull();
        expect(
          host
            .findByTestId(appRoot, 'file-list-stage-all')
            ?.getAttribute('disabled'),
        ).not.toBeNull();

        // 5. 释放建锁前挂起的普通 Diff #3（合法响应）-> 绝不解锁，恢复横幅仍在、Stage All 仍禁用且 0 新增 IPC
        preLockNormalDiff3Deferred.resolve(
          makeTextDiff({
            repoId,
            repoPath,
            basis: 'Unstaged',
            stateVersion: 4,
            indexVersion: 3,
            requestId: diff3RequestId,
            sourceFingerprint: 'sha256:fp-path-b1-prelock3',
          }),
        );
        await flushMicrotasks(24);
        flushSync();
        expect(
          host.findByTestId(appRoot, 'branch-recovery-banner'),
        ).not.toBeNull();
        expect(
          host
            .findByTestId(appRoot, 'file-list-stage-all')
            ?.getAttribute('disabled'),
        ).not.toBeNull();

        host.dispatchEvent(
          host.findByTestId(appRoot, 'file-list-stage-all')!,
          'click',
        );
        await actionsStore.dispatchAction('working_copy.stage_all', {
          focusScope: 'file_list',
          isTextInputFocused: false,
          hasRepo: true,
          hasSelection: true,
          hasStagedChanges: true,
          hasUnstagedChanges: true,
          hasActiveOperation: false,
          hasUpstream: true,
          isBusy: false,
        });
        await flushMicrotasks(8);
        expect(stagePathsIpcCount).toBe(0);

        // 6. 释放自动补偿发起的新绑定 Diff #4（合法响应）-> 顺利解锁并放行 Stage All
        autoRecoveryDiff4Deferred.resolve(
          makeTextDiff({
            repoId,
            repoPath,
            basis: 'Unstaged',
            stateVersion: 4,
            indexVersion: 3,
            requestId: diff4RequestId,
            sourceFingerprint: 'sha256:fp-path-b1-recovery4',
          }),
        );
        await flushMicrotasks(24);
        flushSync();
        expect(host.findByTestId(appRoot, 'branch-recovery-banner')).toBeNull();
        expect(
          host
            .findByTestId(appRoot, 'file-list-stage-all')
            ?.getAttribute('disabled'),
        ).toBeNull();

        host.dispatchEvent(
          host.findByTestId(appRoot, 'file-list-stage-all')!,
          'click',
        );
        await flushMicrotasks(12);
        expect(stagePathsIpcCount).toBe(1);

        unmount(mountedApp);
      }

      // === 变体 B-2：Stage Hunk 挂起期间同仓切至另一文件，挂起建锁前普通 Diff #3 ===
      {
        repoStore.reset();
        const repoId = 'repo-r6-p1-03-path-b-file';
        const fileA = makeFileEntry({
          repoPath: 'src/path-b-a.ts',
          indexStatus: 'Unmodified',
          worktreeStatus: 'Modified',
        });
        const fileB = makeFileEntry({
          repoPath: 'src/path-b-b.ts',
          indexStatus: 'Unmodified',
          worktreeStatus: 'Modified',
        });
        const fileC = makeFileEntry({
          repoPath: 'src/path-b-c.ts',
          indexStatus: 'Unmodified',
          worktreeStatus: 'Modified',
        });
        const snapV4 = makeSnapshot({
          repoId,
          stateVersion: 4,
          indexVersion: 3,
          files: [fileA, fileB, fileC],
        });
        const refsV4 = makeUpstreamRefTree(
          repoId,
          4,
          snapV4.headOid ?? undefined,
        );

        const applyHunkDeferred = createDeferred<RepoSnapshot>();
        const preLockFileDiff3Deferred = createDeferred<DiffResponse>();
        const autoRecoveryFileDiff4Deferred = createDeferred<DiffResponse>();
        let diffFetchCount = 0;
        let diff3RequestId = '';
        let diff3RepoPath = '';
        let diff4RequestId = '';
        let diff4RepoPath = '';
        let snapshotCallCount = 0;
        let stagePathsIpcCount = 0;

        setIpcTransportAdapter({
          async invoke<T>(
            command: string,
            args?: Record<string, unknown>,
          ): Promise<T> {
            if (command === IPC_COMMANDS.PING) {
              const req = args?.request as { nonce?: string } | undefined;
              return {
                pong: 'pong',
                nonce: req?.nonce ?? '',
                serverTimeMs: Date.now(),
              } as T;
            }
            if (command === IPC_COMMANDS.APP_BOOTSTRAP) {
              return {
                platform: 'macos',
                appVersion: '0.1.0',
                isolatedMode: false,
                thresholds: {
                  maxDiffLines: 10000,
                  maxDiffBytes: 2 * 1024 * 1024,
                  maxLineChars: 4000,
                  chunkLines: 400,
                  chunkBytes: 128 * 1024,
                },
              } as T;
            }
            if (command === IPC_COMMANDS.ACTION_DISPATCH) {
              const actionId = String(args?.actionId ?? '');
              if (actionId === 'ai.secret.status') {
                return { configured: false, activeConfigVersion: 0 } as T;
              }
              if (actionId.startsWith('window.bound_repo_snapshot')) {
                return { bound: false, snapshot: null } as T;
              }
              return { ok: true } as T;
            }
            if (command === IPC_COMMANDS.BOOKMARKS_LIST) {
              return {
                schemaVersion: 1,
                folders: [],
                bookmarks: [],
                recentRepos: [],
              } as T;
            }
            if (command === IPC_COMMANDS.REPO_LIST_REFS) {
              return refsV4 as T;
            }
            if (command === IPC_COMMANDS.REPO_GET_SNAPSHOT) {
              snapshotCallCount += 1;
              return snapV4 as T;
            }
            if (command === IPC_COMMANDS.REPO_GET_DIFF) {
              diffFetchCount += 1;
              const req = args?.request as DiffRequest;
              // #1 fileA；#2 fileB；#3 切至 fileC 挂起的建锁前普通 Diff；#4 自动补偿强制发起的 fileC 新绑定 Diff
              if (diffFetchCount === 3) {
                diff3RequestId = req.requestId ?? 'req-path-b2-3';
                diff3RepoPath = req.repoPath;
                return (await preLockFileDiff3Deferred.promise) as T;
              }
              if (diffFetchCount === 4) {
                diff4RequestId = req.requestId ?? 'req-path-b2-4';
                diff4RepoPath = req.repoPath;
                return (await autoRecoveryFileDiff4Deferred.promise) as T;
              }
              return makeTextDiff({
                repoId: req.repoId,
                repoPath: req.repoPath,
                basis: req.basis,
                stateVersion: req.stateVersion,
                indexVersion: req.indexVersion,
                requestId: req.requestId ?? `req-path-b2-${diffFetchCount}`,
                sourceFingerprint: `sha256:fp-path-b2-${diffFetchCount}`,
              }) as T;
            }
            if (command === IPC_COMMANDS.REPO_APPLY_HUNK) {
              return (await applyHunkDeferred.promise) as T;
            }
            if (command === IPC_COMMANDS.REPO_STAGE_PATHS) {
              stagePathsIpcCount += 1;
              return makeSnapshot({
                ...snapV4,
                stateVersion: 5,
                indexVersion: 4,
              }) as T;
            }
            return snapV4 as T;
          },
        });

        const gen = repoStore.selectRepo(repoId);
        repoStore.applySnapshot(snapV4, { generation: gen });

        const appRoot = host.createHostRoot();
        const mountedApp = mount(ClientApp, {
          target: appRoot,
          renderer: host.renderer,
          props: { windowLabel: 'main' },
        });
        await flushMicrotasks(20);
        flushSync();

        const fileRows = host.findAllByTestId(appRoot, 'file-list-file-row');
        expect(fileRows.length).toBe(3);

        // 1. 选中 fileA 加载初始 Diff #1
        host.dispatchEvent(fileRows[0], 'click');
        await flushMicrotasks(16);
        flushSync();
        expect(diffFetchCount).toBe(1);

        // 2. 点击 Stage Hunk 挂起写请求
        host.dispatchEvent(
          host.findByTestId(appRoot, 'hunk-action-stage-0')!,
          'click',
        );
        await flushMicrotasks(8);
        flushSync();

        // 3. 在 Hunk 写请求返回前同仓切至 fileB（Diff #2）再切至 fileC，挂起建锁前普通 Diff #3
        host.dispatchEvent(fileRows[1], 'click');
        await flushMicrotasks(16);
        flushSync();
        expect(diffFetchCount).toBe(2);

        host.dispatchEvent(fileRows[2], 'click');
        await flushMicrotasks(12);
        flushSync();
        expect(diffFetchCount).toBe(3);
        expect(diff3RepoPath).toBe('src/path-b-c.ts');
        expect(diff3RequestId.length).toBeGreaterThan(0);

        // 4. 释放 Hunk 请求抛出恢复错误 -> 自动补偿接纳同版本快照，必须强制发起针对当前选中 fileC 的全新 Diff #4
        applyHunkDeferred.reject({
          code: 'IoError',
          message: 'Hunk applied but rescan failed (path B file switch)',
          retryable: true,
          details: {
            needsRecovery: true,
            writeSucceeded: true,
            rescanError: 'post-write rescan failed',
          },
          latestStateVersion: 4,
          latestIndexVersion: 3,
        } satisfies CommandError);
        await flushMicrotasks(24);
        flushSync();
        expect(snapshotCallCount).toBe(1);
        expect(diffFetchCount).toBe(4);
        expect(diff4RepoPath).toBe('src/path-b-c.ts');
        expect(diff4RequestId.length).toBeGreaterThan(0);
        expect(diff4RequestId).not.toBe(diff3RequestId);
        expect(
          host.findByTestId(appRoot, 'branch-recovery-banner'),
        ).not.toBeNull();
        expect(
          host
            .findByTestId(appRoot, 'file-list-stage-all')
            ?.getAttribute('disabled'),
        ).not.toBeNull();

        // 5. 释放建锁前挂起的 fileC 普通 Diff #3（合法响应）-> 绝不解锁，恢复横幅仍在、Stage All 禁用且 0 新增 IPC
        preLockFileDiff3Deferred.resolve(
          makeTextDiff({
            repoId,
            repoPath: 'src/path-b-c.ts',
            basis: 'Unstaged',
            stateVersion: 4,
            indexVersion: 3,
            requestId: diff3RequestId,
            sourceFingerprint: 'sha256:fp-path-b2-prelock3',
          }),
        );
        await flushMicrotasks(24);
        flushSync();
        expect(
          host.findByTestId(appRoot, 'branch-recovery-banner'),
        ).not.toBeNull();
        expect(
          host
            .findByTestId(appRoot, 'file-list-stage-all')
            ?.getAttribute('disabled'),
        ).not.toBeNull();

        host.dispatchEvent(
          host.findByTestId(appRoot, 'file-list-stage-all')!,
          'click',
        );
        await actionsStore.dispatchAction('working_copy.stage_all', {
          focusScope: 'file_list',
          isTextInputFocused: false,
          hasRepo: true,
          hasSelection: true,
          hasStagedChanges: false,
          hasUnstagedChanges: true,
          hasActiveOperation: false,
          hasUpstream: true,
          isBusy: false,
        });
        await flushMicrotasks(8);
        expect(stagePathsIpcCount).toBe(0);

        // 6. 释放自动补偿发起的新绑定 Diff #4（合法响应）-> 顺利解锁并放行 Stage All
        autoRecoveryFileDiff4Deferred.resolve(
          makeTextDiff({
            repoId,
            repoPath: 'src/path-b-c.ts',
            basis: 'Unstaged',
            stateVersion: 4,
            indexVersion: 3,
            requestId: diff4RequestId,
            sourceFingerprint: 'sha256:fp-path-b2-recovery4',
          }),
        );
        await flushMicrotasks(24);
        flushSync();
        expect(host.findByTestId(appRoot, 'branch-recovery-banner')).toBeNull();
        expect(
          host
            .findByTestId(appRoot, 'file-list-stage-all')
            ?.getAttribute('disabled'),
        ).toBeNull();

        host.dispatchEvent(
          host.findByTestId(appRoot, 'file-list-stage-all')!,
          'click',
        );
        await flushMicrotasks(12);
        expect(stagePathsIpcCount).toBe(1);

        unmount(mountedApp);
      }
    } finally {
      restoreGlobals();
    }
  });
});

describe('12B.3 第 9 轮最终单点收口回归（R6-P1-03 路径 A：手动快照在途时旧 Diff #2 先返回）', () => {
  it('R6-P1-03 路径 A（手动快照在途）：完整 App.svelte 下覆盖 v4/i3→v4/i3、v4/i3→v5/i4、v5/i3→v6/i4 与 v5/i4→v5/i4 四种组合，旧自动补偿 Diff #2 先返回绝不提前清锁，随后同版本强制发独立 Diff #3、升版 Diff #3 挂起与错误 requestId 拒收均保持阻断且 0 IPC，仅合法确认后才解锁', async () => {
    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    try {
      const ClientApp = await compileClientSvelteComponent<
        Record<string, unknown>
      >('src/App.svelte', host.renderer);

      const twoHunkLines = [
        makeLine('Context', 'const a = 1;', 1, 1, 'hunk-0'),
        makeLine('Deletion', 'const b = 2;', 2, null, 'hunk-0'),
        makeLine('Addition', 'const b = 20;', null, 2, 'hunk-0'),
        makeLine('Context', 'const c = 3;', 3, 3, 'hunk-1'),
        makeLine('Deletion', 'const d = 4;', 4, null, 'hunk-1'),
        makeLine('Addition', 'const d = 40;', null, 4, 'hunk-1'),
      ];
      const remainingSecondHunkLines = [
        makeLine('Context', 'const c = 3;', 3, 3, 'hunk-0'),
        makeLine('Deletion', 'const d = 4;', 4, null, 'hunk-0'),
        makeLine('Addition', 'const d = 40;', null, 4, 'hunk-0'),
      ];

      const scenarios: ReadonlyArray<{
        readonly name: string;
        readonly repoId: string;
        readonly repoPath: string;
        readonly autoSnapVersion: { readonly state: number; readonly index: number };
        readonly manualSnapVersion: { readonly state: number; readonly index: number };
        readonly diff3Mode: 'accept' | 'reject_bad_request_id_then_retry';
      }> = [
        {
          name: '同版本 v4/i3 -> 手动同版本 v4/i3',
          repoId: 'repo-r9-inflight-same-v4i3',
          repoPath: 'src/r9-inflight-same-v4i3.ts',
          autoSnapVersion: { state: 4, index: 3 },
          manualSnapVersion: { state: 4, index: 3 },
          diff3Mode: 'accept',
        },
        {
          name: '同版本 v4/i3 -> 手动升版 v5/i4（新 Diff #3 挂起禁写后合法确认）',
          repoId: 'repo-r9-inflight-v4i3-to-v5i4',
          repoPath: 'src/r9-inflight-v4i3-to-v5i4.ts',
          autoSnapVersion: { state: 4, index: 3 },
          manualSnapVersion: { state: 5, index: 4 },
          diff3Mode: 'accept',
        },
        {
          name: '升版 v5/i3 -> 手动升版 v6/i4（新 Diff #3 返回错误 requestId 拒收后再次刷新解锁）',
          repoId: 'repo-r9-inflight-v5i3-to-v6i4-bad-id',
          repoPath: 'src/r9-inflight-v5i3-to-v6i4-bad-id.ts',
          autoSnapVersion: { state: 5, index: 3 },
          manualSnapVersion: { state: 6, index: 4 },
          diff3Mode: 'reject_bad_request_id_then_retry',
        },
        {
          name: '升版 v5/i4 -> 手动同版本 v5/i4（同版本强制发起独立 Diff #3）',
          repoId: 'repo-r9-inflight-same-v5i4',
          repoPath: 'src/r9-inflight-same-v5i4.ts',
          autoSnapVersion: { state: 5, index: 4 },
          manualSnapVersion: { state: 5, index: 4 },
          diff3Mode: 'accept',
        },
      ];

      for (const scenario of scenarios) {
        repoStore.reset();
        const entry = makeFileEntry({
          repoPath: scenario.repoPath,
          indexStatus: 'Unmodified',
          worktreeStatus: 'Modified',
        });
        const snapV4 = makeSnapshot({
          repoId: scenario.repoId,
          stateVersion: 4,
          indexVersion: 3,
          files: [entry],
        });
        const autoSnap = makeSnapshot({
          repoId: scenario.repoId,
          stateVersion: scenario.autoSnapVersion.state,
          indexVersion: scenario.autoSnapVersion.index,
          files: [
            makeFileEntry({
              repoPath: scenario.repoPath,
              indexStatus: 'Modified',
              worktreeStatus: 'Modified',
            }),
          ],
        });
        const manualSnap = makeSnapshot({
          repoId: scenario.repoId,
          stateVersion: scenario.manualSnapVersion.state,
          indexVersion: scenario.manualSnapVersion.index,
          files: [
            makeFileEntry({
              repoPath: scenario.repoPath,
              indexStatus: 'Modified',
              worktreeStatus: 'Modified',
            }),
          ],
        });
        const refs = makeUpstreamRefTree(
          scenario.repoId,
          manualSnap.stateVersion,
          snapV4.headOid ?? undefined,
        );

        const autoDiff2Deferred = createDeferred<DiffResponse>();
        const manualSnap2Deferred = createDeferred<RepoSnapshot>();
        const manualDiff3Deferred = createDeferred<DiffResponse>();
        const retryDiff4Deferred = createDeferred<DiffResponse>();
        let snapshotCallCount = 0;
        let diffFetchCount = 0;
        let diff2RequestId = '';
        let diff3RequestId = '';
        let diff3ReqVersion: { state: number; index: number } | null = null;
        let diff4RequestId = '';
        let stagePathsIpcCount = 0;

        setIpcTransportAdapter({
          async invoke<T>(
            command: string,
            args?: Record<string, unknown>,
          ): Promise<T> {
            if (command === IPC_COMMANDS.PING) {
              const req = args?.request as { nonce?: string } | undefined;
              return {
                pong: 'pong',
                nonce: req?.nonce ?? '',
                serverTimeMs: Date.now(),
              } as T;
            }
            if (command === IPC_COMMANDS.APP_BOOTSTRAP) {
              return {
                platform: 'macos',
                appVersion: '0.1.0',
                isolatedMode: false,
                thresholds: {
                  maxDiffLines: 10000,
                  maxDiffBytes: 2 * 1024 * 1024,
                  maxLineChars: 4000,
                  chunkLines: 400,
                  chunkBytes: 128 * 1024,
                },
              } as T;
            }
            if (command === IPC_COMMANDS.ACTION_DISPATCH) {
              const actionId = String(args?.actionId ?? '');
              if (actionId === 'ai.secret.status') {
                return { configured: false, activeConfigVersion: 0 } as T;
              }
              if (actionId.startsWith('window.bound_repo_snapshot')) {
                return { bound: false, snapshot: null } as T;
              }
              return { ok: true } as T;
            }
            if (command === IPC_COMMANDS.BOOKMARKS_LIST) {
              return {
                schemaVersion: 1,
                folders: [],
                bookmarks: [],
                recentRepos: [],
              } as T;
            }
            if (command === IPC_COMMANDS.REPO_LIST_REFS) {
              return refs as T;
            }
            if (command === IPC_COMMANDS.REPO_GET_SNAPSHOT) {
              snapshotCallCount += 1;
              // #1 自动补偿快照；#2 挂起的手动 Refresh 快照；#3 拒收后再次手动 Refresh 的新快照对象
              if (snapshotCallCount === 1) {
                return autoSnap as T;
              }
              if (snapshotCallCount === 2) {
                return (await manualSnap2Deferred.promise) as T;
              }
              return makeSnapshot({
                ...manualSnap,
                files: [...manualSnap.files],
              }) as T;
            }
            if (command === IPC_COMMANDS.REPO_GET_DIFF) {
              diffFetchCount += 1;
              const req = args?.request as DiffRequest;
              if (diffFetchCount === 1) {
                return makeTextDiff({
                  repoId: req.repoId,
                  repoPath: req.repoPath,
                  basis: req.basis,
                  stateVersion: req.stateVersion,
                  indexVersion: req.indexVersion,
                  requestId: req.requestId ?? 'req-r9-1',
                  sourceFingerprint: `sha256:fp-${scenario.repoId}-init`,
                  lines: twoHunkLines,
                }) as T;
              }
              if (diffFetchCount === 2) {
                diff2RequestId = req.requestId ?? 'req-r9-2';
                return (await autoDiff2Deferred.promise) as T;
              }
              if (diffFetchCount === 3) {
                diff3RequestId = req.requestId ?? 'req-r9-3';
                diff3ReqVersion = {
                  state: req.stateVersion,
                  index: req.indexVersion,
                };
                return (await manualDiff3Deferred.promise) as T;
              }
              if (diffFetchCount === 4) {
                diff4RequestId = req.requestId ?? 'req-r9-4';
                return (await retryDiff4Deferred.promise) as T;
              }
              return makeTextDiff({
                repoId: req.repoId,
                repoPath: req.repoPath,
                basis: req.basis,
                stateVersion: req.stateVersion,
                indexVersion: req.indexVersion,
                requestId: req.requestId ?? `req-r9-${diffFetchCount}`,
                sourceFingerprint: `sha256:fp-${scenario.repoId}-extra`,
                lines: remainingSecondHunkLines,
              }) as T;
            }
            if (command === IPC_COMMANDS.REPO_APPLY_HUNK) {
              throw {
                code: 'IoError',
                message: `Hunk applied but post-write rescan failed (${scenario.name})`,
                retryable: true,
                details: {
                  needsRecovery: true,
                  writeSucceeded: true,
                  rescanError: 'post-write rescan failed',
                },
                latestStateVersion: scenario.autoSnapVersion.state,
                latestIndexVersion: scenario.autoSnapVersion.index,
              } satisfies CommandError;
            }
            if (command === IPC_COMMANDS.REPO_STAGE_PATHS) {
              stagePathsIpcCount += 1;
              return makeSnapshot({
                ...manualSnap,
                stateVersion: manualSnap.stateVersion + 1,
                indexVersion: manualSnap.indexVersion + 1,
              }) as T;
            }
            return manualSnap as T;
          },
        });

        const gen = repoStore.selectRepo(scenario.repoId);
        repoStore.applySnapshot(snapV4, { generation: gen });

        const appRoot = host.createHostRoot();
        const mountedApp = mount(ClientApp, {
          target: appRoot,
          renderer: host.renderer,
          props: { windowLabel: 'main' },
        });
        await flushMicrotasks(20);
        flushSync();

        const assertRecoveryLockedZeroStage = async (): Promise<void> => {
          expect(
            host.findByTestId(appRoot, 'branch-recovery-banner'),
          ).not.toBeNull();
          expect(
            host
              .findByTestId(appRoot, 'file-list-stage-all')
              ?.getAttribute('disabled'),
          ).not.toBeNull();
          host.dispatchEvent(
            host.findByTestId(appRoot, 'file-list-stage-all')!,
            'click',
          );
          await actionsStore.dispatchAction('working_copy.stage_all', {
            focusScope: 'file_list',
            isTextInputFocused: false,
            hasRepo: true,
            hasSelection: true,
            hasStagedChanges: true,
            hasUnstagedChanges: true,
            hasActiveOperation: false,
            hasUpstream: true,
            isBusy: false,
          });
          await flushMicrotasks(8);
          expect(stagePathsIpcCount).toBe(0);
        };

        // 1. 选中含两个 Hunk 的文件并加载初始 Diff #1
        host.dispatchEvent(
          host.findByTestId(appRoot, 'file-list-file-row')!,
          'click',
        );
        await flushMicrotasks(16);
        flushSync();
        expect(diffFetchCount).toBe(1);
        expect(host.findByTestId(appRoot, 'hunk-action-stage-0')).not.toBeNull();
        expect(host.findByTestId(appRoot, 'hunk-action-stage-1')).not.toBeNull();

        // 2. 点击 Stage Hunk 返回 needsRecovery: true -> 自动补偿接纳快照并挂起 Diff #2
        host.dispatchEvent(
          host.findByTestId(appRoot, 'hunk-action-stage-0')!,
          'click',
        );
        await flushMicrotasks(24);
        flushSync();
        expect(snapshotCallCount).toBe(1);
        expect(diffFetchCount).toBe(2);
        expect(diff2RequestId.length).toBeGreaterThan(0);
        await assertRecoveryLockedZeroStage();

        // 3. 点击工具栏 Refresh 发起第二次 repo_get_snapshot，但手动快照 #2 挂起尚未返回
        host.dispatchEvent(
          host.findByTestId(appRoot, 'toolbar-btn-refresh')!,
          'click',
        );
        await flushMicrotasks(12);
        flushSync();
        expect(snapshotCallCount).toBe(2);
        expect(diffFetchCount).toBe(2);

        // 4. 在手动快照 #2 仍挂起期间，释放旧自动补偿 Diff #2 返回合法响应 -> 必须保持恢复锁、恢复横幅仍在、Stage All 禁用且 0 IPC
        autoDiff2Deferred.resolve(
          makeTextDiff({
            repoId: scenario.repoId,
            repoPath: scenario.repoPath,
            basis: 'Unstaged',
            stateVersion: scenario.autoSnapVersion.state,
            indexVersion: scenario.autoSnapVersion.index,
            requestId: diff2RequestId,
            sourceFingerprint: `sha256:fp-${scenario.repoId}-auto2`,
            lines: remainingSecondHunkLines,
          }),
        );
        await flushMicrotasks(24);
        flushSync();
        expect(diffFetchCount).toBe(2);
        await assertRecoveryLockedZeroStage();

        // 5. 释放挂起的手动快照 #2 -> 无论同版本还是升版，必须强制发起绑定最新身份的独立 Diff #3（新 requestId）且挂起期间不可写
        manualSnap2Deferred.resolve(manualSnap);
        await flushMicrotasks(24);
        flushSync();
        expect(diffFetchCount).toBe(3);
        expect(diff3RequestId.length).toBeGreaterThan(0);
        expect(diff3RequestId).not.toBe(diff2RequestId);
        expect(diff3ReqVersion).toEqual(scenario.manualSnapVersion);
        await assertRecoveryLockedZeroStage();

        if (scenario.diff3Mode === 'accept') {
          // 6A. 释放合法 Diff #3 -> 干净解锁并放行 Stage All（IPC +1）
          manualDiff3Deferred.resolve(
            makeTextDiff({
              repoId: scenario.repoId,
              repoPath: scenario.repoPath,
              basis: 'Unstaged',
              stateVersion: scenario.manualSnapVersion.state,
              indexVersion: scenario.manualSnapVersion.index,
              requestId: diff3RequestId,
              sourceFingerprint: `sha256:fp-${scenario.repoId}-manual3`,
              lines: remainingSecondHunkLines,
            }),
          );
          await flushMicrotasks(24);
          flushSync();
          expect(
            host.findByTestId(appRoot, 'branch-recovery-banner'),
          ).toBeNull();
          expect(
            host
              .findByTestId(appRoot, 'file-list-stage-all')
              ?.getAttribute('disabled'),
          ).toBeNull();

          host.dispatchEvent(
            host.findByTestId(appRoot, 'file-list-stage-all')!,
            'click',
          );
          await flushMicrotasks(12);
          expect(stagePathsIpcCount).toBe(1);
        } else {
          // 6B. 升版新 Diff #3 返回错误 requestId 被拒收 -> 必须继续保持恢复锁、恢复横幅仍在且 Stage IPC 仍为 0
          manualDiff3Deferred.resolve(
            makeTextDiff({
              repoId: scenario.repoId,
              repoPath: scenario.repoPath,
              basis: 'Unstaged',
              stateVersion: scenario.manualSnapVersion.state,
              indexVersion: scenario.manualSnapVersion.index,
              requestId: `wrong-request-id-for-${scenario.repoId}`,
              sourceFingerprint: `sha256:fp-${scenario.repoId}-manual3-bad`,
              lines: remainingSecondHunkLines,
            }),
          );
          await flushMicrotasks(24);
          flushSync();
          await assertRecoveryLockedZeroStage();

          // 7B. 再次点击工具栏 Refresh 接纳快照并挂起合法 Diff #4 -> 挂起期间仍禁写，合法接纳后正常解锁并放行 Stage All
          await new Promise((resolve) => setTimeout(resolve, 95));
          host.dispatchEvent(
            host.findByTestId(appRoot, 'toolbar-btn-refresh')!,
            'click',
          );
          await flushMicrotasks(24);
          flushSync();
          expect(snapshotCallCount).toBe(3);
          expect(diffFetchCount).toBe(4);
          expect(diff4RequestId.length).toBeGreaterThan(0);
          expect(diff4RequestId).not.toBe(diff3RequestId);
          await assertRecoveryLockedZeroStage();

          retryDiff4Deferred.resolve(
            makeTextDiff({
              repoId: scenario.repoId,
              repoPath: scenario.repoPath,
              basis: 'Unstaged',
              stateVersion: scenario.manualSnapVersion.state,
              indexVersion: scenario.manualSnapVersion.index,
              requestId: diff4RequestId,
              sourceFingerprint: `sha256:fp-${scenario.repoId}-retry4`,
              lines: remainingSecondHunkLines,
            }),
          );
          await flushMicrotasks(24);
          flushSync();
          expect(
            host.findByTestId(appRoot, 'branch-recovery-banner'),
          ).toBeNull();
          expect(
            host
              .findByTestId(appRoot, 'file-list-stage-all')
              ?.getAttribute('disabled'),
          ).toBeNull();

          host.dispatchEvent(
            host.findByTestId(appRoot, 'file-list-stage-all')!,
            'click',
          );
          await flushMicrotasks(12);
          expect(stagePathsIpcCount).toBe(1);
        }

        unmount(mountedApp);
      }
    } finally {
      restoreGlobals();
    }
  });

  it('R6-P1-03 路径 A（恢复横幅刷新与快照失败）：恢复横幅点击刷新恢复且快照挂起期间旧 Diff #2 先返回绝不解锁，手动快照失败后仍保持恢复锁，再次合法刷新并确认新 Diff 后解锁；主壳同时分离 refreshAttemptSeq 与 refreshSuccessSeq 并双校验 clearRepoNeedsRecovery', async () => {
    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    try {
      const ClientApp = await compileClientSvelteComponent<
        Record<string, unknown>
      >('src/App.svelte', host.renderer);

      const repoId = 'repo-r9-banner-recover-inflight';
      const repoPath = 'src/r9-banner-recover-inflight.ts';
      const snapV4 = makeSnapshot({
        repoId,
        stateVersion: 4,
        indexVersion: 3,
        files: [
          makeFileEntry({
            repoPath,
            indexStatus: 'Unmodified',
            worktreeStatus: 'Modified',
          }),
        ],
      });
      const autoSnapV4 = makeSnapshot({
        repoId,
        stateVersion: 4,
        indexVersion: 3,
        files: [
          makeFileEntry({
            repoPath,
            indexStatus: 'Modified',
            worktreeStatus: 'Modified',
          }),
        ],
      });
      const refsV4 = makeUpstreamRefTree(repoId, 4, snapV4.headOid ?? undefined);

      const autoDiff2Deferred = createDeferred<DiffResponse>();
      const bannerSnap2Deferred = createDeferred<RepoSnapshot>();
      const bannerDiff3Deferred = createDeferred<DiffResponse>();
      let snapshotCallCount = 0;
      let diffFetchCount = 0;
      let diff2RequestId = '';
      let diff3RequestId = '';
      let stagePathsIpcCount = 0;

      setIpcTransportAdapter({
        async invoke<T>(
          command: string,
          args?: Record<string, unknown>,
        ): Promise<T> {
          if (command === IPC_COMMANDS.PING) {
            const req = args?.request as { nonce?: string } | undefined;
            return {
              pong: 'pong',
              nonce: req?.nonce ?? '',
              serverTimeMs: Date.now(),
            } as T;
          }
          if (command === IPC_COMMANDS.APP_BOOTSTRAP) {
            return {
              platform: 'macos',
              appVersion: '0.1.0',
              isolatedMode: false,
              thresholds: {
                maxDiffLines: 10000,
                maxDiffBytes: 2 * 1024 * 1024,
                maxLineChars: 4000,
                chunkLines: 400,
                chunkBytes: 128 * 1024,
              },
            } as T;
          }
          if (command === IPC_COMMANDS.ACTION_DISPATCH) {
            const actionId = String(args?.actionId ?? '');
            if (actionId === 'ai.secret.status') {
              return { configured: false, activeConfigVersion: 0 } as T;
            }
            if (actionId.startsWith('window.bound_repo_snapshot')) {
              return { bound: false, snapshot: null } as T;
            }
            return { ok: true } as T;
          }
          if (command === IPC_COMMANDS.BOOKMARKS_LIST) {
            return {
              schemaVersion: 1,
              folders: [],
              bookmarks: [],
              recentRepos: [],
            } as T;
          }
          if (command === IPC_COMMANDS.REPO_LIST_REFS) {
            return refsV4 as T;
          }
          if (command === IPC_COMMANDS.REPO_GET_SNAPSHOT) {
            snapshotCallCount += 1;
            if (snapshotCallCount === 1) {
              return autoSnapV4 as T;
            }
            if (snapshotCallCount === 2) {
              return (await bannerSnap2Deferred.promise) as T;
            }
            return makeSnapshot({
              ...autoSnapV4,
              files: [...autoSnapV4.files],
            }) as T;
          }
          if (command === IPC_COMMANDS.REPO_GET_DIFF) {
            diffFetchCount += 1;
            const req = args?.request as DiffRequest;
            if (diffFetchCount === 2) {
              diff2RequestId = req.requestId ?? 'req-r9-banner-2';
              return (await autoDiff2Deferred.promise) as T;
            }
            if (diffFetchCount === 3) {
              diff3RequestId = req.requestId ?? 'req-r9-banner-3';
              return (await bannerDiff3Deferred.promise) as T;
            }
            return makeTextDiff({
              repoId: req.repoId,
              repoPath: req.repoPath,
              basis: req.basis,
              stateVersion: req.stateVersion,
              indexVersion: req.indexVersion,
              requestId: req.requestId ?? `req-r9-banner-${diffFetchCount}`,
              sourceFingerprint: `sha256:fp-r9-banner-${diffFetchCount}`,
            }) as T;
          }
          if (command === IPC_COMMANDS.REPO_APPLY_HUNK) {
            throw {
              code: 'IoError',
              message: 'Hunk applied but post-write rescan failed (banner)',
              retryable: true,
              details: {
                needsRecovery: true,
                writeSucceeded: true,
                rescanError: 'post-write rescan failed',
              },
              latestStateVersion: 4,
              latestIndexVersion: 3,
            } satisfies CommandError;
          }
          if (command === IPC_COMMANDS.REPO_STAGE_PATHS) {
            stagePathsIpcCount += 1;
            return makeSnapshot({
              ...autoSnapV4,
              stateVersion: 5,
              indexVersion: 4,
            }) as T;
          }
          return autoSnapV4 as T;
        },
      });

      const gen = repoStore.selectRepo(repoId);
      repoStore.applySnapshot(snapV4, { generation: gen });

      const appRoot = host.createHostRoot();
      const mountedApp = mount(ClientApp, {
        target: appRoot,
        renderer: host.renderer,
        props: { windowLabel: 'main' },
      });
      await flushMicrotasks(20);
      flushSync();

      // 1. 选中文件加载初始 Diff #1 并触发 Stage Hunk 返回 needsRecovery -> 自动补偿挂起 Diff #2
      host.dispatchEvent(
        host.findByTestId(appRoot, 'file-list-file-row')!,
        'click',
      );
      await flushMicrotasks(16);
      flushSync();
      host.dispatchEvent(
        host.findByTestId(appRoot, 'hunk-action-stage-0')!,
        'click',
      );
      await flushMicrotasks(24);
      flushSync();
      expect(snapshotCallCount).toBe(1);
      expect(diffFetchCount).toBe(2);

      // 2. 点击恢复横幅「刷新恢复」按钮，挂起快照 #2（尚未返回）
      host.dispatchEvent(
        host.findByTestId(appRoot, 'branch-recovery-refresh-btn')!,
        'click',
      );
      await flushMicrotasks(12);
      flushSync();
      expect(snapshotCallCount).toBe(2);

      // 3. 在恢复横幅快照 #2 挂起期间先释放旧 Diff #2 -> 必须继续阻断且 0 Stage IPC
      autoDiff2Deferred.resolve(
        makeTextDiff({
          repoId,
          repoPath,
          basis: 'Unstaged',
          stateVersion: 4,
          indexVersion: 3,
          requestId: diff2RequestId,
          sourceFingerprint: 'sha256:fp-r9-banner-auto2',
        }),
      );
      await flushMicrotasks(24);
      flushSync();
      expect(
        host.findByTestId(appRoot, 'branch-recovery-banner'),
      ).not.toBeNull();
      expect(
        host
          .findByTestId(appRoot, 'file-list-stage-all')
          ?.getAttribute('disabled'),
      ).not.toBeNull();
      host.dispatchEvent(
        host.findByTestId(appRoot, 'file-list-stage-all')!,
        'click',
      );
      await flushMicrotasks(8);
      expect(stagePathsIpcCount).toBe(0);

      // 4. 恢复横幅快照 #2 失败抛错 -> refreshSuccessSeq 不推进，恢复锁必须继续保持生效
      bannerSnap2Deferred.reject({
        code: 'IoError',
        message: 'git status failed during recovery refresh',
        retryable: true,
        details: null,
      } satisfies CommandError);
      await flushMicrotasks(24);
      flushSync();
      expect(diffFetchCount).toBe(2);
      expect(
        host.findByTestId(appRoot, 'branch-recovery-banner'),
      ).not.toBeNull();
      expect(
        host
          .findByTestId(appRoot, 'file-list-stage-all')
          ?.getAttribute('disabled'),
      ).not.toBeNull();
      host.dispatchEvent(
        host.findByTestId(appRoot, 'file-list-stage-all')!,
        'click',
      );
      await flushMicrotasks(8);
      expect(stagePathsIpcCount).toBe(0);

      // 5. 再次点击恢复横幅「刷新恢复」成功接纳同版本快照 -> 强制发起独立 Diff #3，确认后解锁
      host.dispatchEvent(
        host.findByTestId(appRoot, 'branch-recovery-refresh-btn')!,
        'click',
      );
      await flushMicrotasks(24);
      flushSync();
      expect(snapshotCallCount).toBe(3);
      expect(diffFetchCount).toBe(3);
      expect(diff3RequestId.length).toBeGreaterThan(0);
      expect(diff3RequestId).not.toBe(diff2RequestId);
      expect(
        host.findByTestId(appRoot, 'branch-recovery-banner'),
      ).not.toBeNull();

      bannerDiff3Deferred.resolve(
        makeTextDiff({
          repoId,
          repoPath,
          basis: 'Unstaged',
          stateVersion: 4,
          indexVersion: 3,
          requestId: diff3RequestId,
          sourceFingerprint: 'sha256:fp-r9-banner-3',
        }),
      );
      await flushMicrotasks(24);
      flushSync();
      expect(host.findByTestId(appRoot, 'branch-recovery-banner')).toBeNull();
      expect(
        host
          .findByTestId(appRoot, 'file-list-stage-all')
          ?.getAttribute('disabled'),
      ).toBeNull();

      host.dispatchEvent(
        host.findByTestId(appRoot, 'file-list-stage-all')!,
        'click',
      );
      await flushMicrotasks(12);
      expect(stagePathsIpcCount).toBe(1);

      unmount(mountedApp);

      // === 附加主壳直测：refreshAttemptSeq 与 refreshSuccessSeq 彻底分离，clearRepoNeedsRecovery 双校验 ===
      {
        repoStore.reset();
        const opState = createRepoOperationState();
        const directRepoId = 'repo-r9-direct-attempt-seq-guard';
        const directGen = repoStore.selectRepo(directRepoId);
        const lockSeq = opState.markRepoNeedsRecovery(
          directRepoId,
          'Hunk 写后重扫失败待 Diff 确认',
          {
            scope: 'working_copy',
            generation: directGen,
            requiresDiffConfirmation: true,
          },
        );
        const successSeq1 = opState.recordRepoRefreshAccepted(
          directRepoId,
          directGen,
          { minLockSeq: lockSeq },
        );
        expect(successSeq1).toBe(1);
        expect(opState.getRepoRefreshAttemptSeq(directRepoId, directGen)).toBe(0);

        // 发起新手动刷新尝试：refreshAttemptSeq 立即推进为 1，refreshSuccessSeq 保持为 1 且绝不提前解除恢复锁
        const attempt1 = opState.beginRepoRefreshAttempt(
          directRepoId,
          directGen,
        );
        expect(attempt1).toBe(1);
        expect(opState.getRepoRefreshAttemptSeq(directRepoId, directGen)).toBe(1);
        expect(opState.getRepoRefreshSuccessSeq(directRepoId, directGen)).toBe(1);
        expect(opState.isRepoNeedsRecovery(directRepoId, directGen)).toBe(true);

        // 缺失 confirmedRefreshAttemptSeq -> 拒清
        expect(
          opState.clearRepoNeedsRecovery(directRepoId, {
            scope: 'working_copy',
            generation: directGen,
            lockSeq,
            diffConfirmed: true,
            confirmedRefreshSeq: successSeq1,
            requireSnapshotRefreshConfirmed: true,
          }),
        ).toBe(false);
        expect(opState.isRepoNeedsRecovery(directRepoId, directGen)).toBe(true);

        // 过期 confirmedRefreshAttemptSeq（0 < 1）-> 拒清
        expect(
          opState.clearRepoNeedsRecovery(directRepoId, {
            scope: 'working_copy',
            generation: directGen,
            lockSeq,
            diffConfirmed: true,
            confirmedRefreshSeq: successSeq1,
            confirmedRefreshAttemptSeq: 0,
            requireSnapshotRefreshConfirmed: true,
          }),
        ).toBe(false);
        expect(opState.isRepoNeedsRecovery(directRepoId, directGen)).toBe(true);

        // 早于 attempt1 的旧快照接纳请求 -> 绝不推进 refreshSuccessSeq
        const blockedOldSnapSeq = opState.recordRepoRefreshAccepted(
          directRepoId,
          directGen,
          { minLockSeq: lockSeq, minRefreshAttemptSeq: 0 },
        );
        expect(blockedOldSnapSeq).toBe(1);
        expect(opState.getRepoRefreshSuccessSeq(directRepoId, directGen)).toBe(1);

        // attempt1 的快照真正接纳 -> refreshSuccessSeq 推进至 2
        const successSeq2 = opState.recordRepoRefreshAccepted(
          directRepoId,
          directGen,
          { minLockSeq: lockSeq, minRefreshAttemptSeq: attempt1 },
        );
        expect(successSeq2).toBe(2);

        // 携带最新 attempt1 但 confirmedRefreshSeq 过期（1 < 2）-> 拒清
        expect(
          opState.clearRepoNeedsRecovery(directRepoId, {
            scope: 'working_copy',
            generation: directGen,
            lockSeq,
            diffConfirmed: true,
            confirmedRefreshSeq: successSeq1,
            confirmedRefreshAttemptSeq: attempt1,
            requireSnapshotRefreshConfirmed: true,
          }),
        ).toBe(false);
        expect(opState.isRepoNeedsRecovery(directRepoId, directGen)).toBe(true);

        // 再次发起新手动刷新尝试 attempt2 -> 旧 attempt1 确认立即失效
        const attempt2 = opState.beginRepoRefreshAttempt(
          directRepoId,
          directGen,
        );
        expect(attempt2).toBe(2);
        expect(
          opState.clearRepoNeedsRecovery(directRepoId, {
            scope: 'working_copy',
            generation: directGen,
            lockSeq,
            diffConfirmed: true,
            confirmedRefreshSeq: successSeq2,
            confirmedRefreshAttemptSeq: attempt1,
            requireSnapshotRefreshConfirmed: true,
          }),
        ).toBe(false);
        expect(opState.isRepoNeedsRecovery(directRepoId, directGen)).toBe(true);

        // attempt2 快照接纳推进至 successSeq3，双确认均匹配最新代次 -> 允许清锁
        const successSeq3 = opState.recordRepoRefreshAccepted(
          directRepoId,
          directGen,
          { minLockSeq: lockSeq, minRefreshAttemptSeq: attempt2 },
        );
        expect(successSeq3).toBe(3);
        expect(
          opState.clearRepoNeedsRecovery(directRepoId, {
            scope: 'working_copy',
            generation: directGen,
            lockSeq,
            diffConfirmed: true,
            confirmedRefreshSeq: successSeq3,
            confirmedRefreshAttemptSeq: attempt2,
            requireSnapshotRefreshConfirmed: true,
          }),
        ).toBe(true);
        expect(opState.isRepoNeedsRecovery(directRepoId, directGen)).toBe(false);
      }
    } finally {
      restoreGlobals();
    }
  });
});

describe('12B.3 第 10 轮最终单点收口回归（R9-P1-01：普通工作副本恢复锁防过期自动补偿升版快照解锁）', () => {
  it('R9-P1-01（完整 App.svelte 双入口 × 双刷新触发 × 升版/同版/广播先到对照）：普通文件暂存恢复锁挂起自动补偿 A 期间触发手动刷新 B，先释放 A 绝不解除恢复锁且在 B 挂起与 B 失败后 Stage IPC 累计保持为 1，仅后续有效手动刷新后解锁', async () => {
    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    try {
      const ClientApp = await compileClientSvelteComponent<
        Record<string, unknown>
      >('src/App.svelte', host.renderer);

      const scenarios: Array<{
        readonly name: string;
        readonly repoId: string;
        readonly repoPath: string;
        readonly stageEntry: 'stage_all' | 'context_menu';
        readonly refreshTrigger: 'toolbar' | 'banner';
        readonly autoMode: 'upgraded_v5_i4' | 'same_v4_i3' | 'broadcast_first_v5_i4';
      }> = [
        {
          name: 'Stage All + 工具栏 Refresh + 自动补偿 A 升版 v5/i4',
          repoId: 'repo-r10-sa-tb-v5',
          repoPath: 'src/r10-sa-tb-v5.ts',
          stageEntry: 'stage_all',
          refreshTrigger: 'toolbar',
          autoMode: 'upgraded_v5_i4',
        },
        {
          name: '右键菜单 Stage + 工具栏 Refresh + 自动补偿 A 升版 v5/i4',
          repoId: 'repo-r10-cm-tb-v5',
          repoPath: 'src/r10-cm-tb-v5.ts',
          stageEntry: 'context_menu',
          refreshTrigger: 'toolbar',
          autoMode: 'upgraded_v5_i4',
        },
        {
          name: 'Stage All + 恢复横幅刷新恢复 + 自动补偿 A 升版 v5/i4',
          repoId: 'repo-r10-sa-bn-v5',
          repoPath: 'src/r10-sa-bn-v5.ts',
          stageEntry: 'stage_all',
          refreshTrigger: 'banner',
          autoMode: 'upgraded_v5_i4',
        },
        {
          name: '右键菜单 Stage + 恢复横幅刷新恢复 + 自动补偿 A 升版 v5/i4',
          repoId: 'repo-r10-cm-bn-v5',
          repoPath: 'src/r10-cm-bn-v5.ts',
          stageEntry: 'context_menu',
          refreshTrigger: 'banner',
          autoMode: 'upgraded_v5_i4',
        },
        {
          name: 'Stage All + 工具栏 Refresh + 自动补偿 A 同版 v4/i3 对照',
          repoId: 'repo-r10-sa-tb-v4',
          repoPath: 'src/r10-sa-tb-v4.ts',
          stageEntry: 'stage_all',
          refreshTrigger: 'toolbar',
          autoMode: 'same_v4_i3',
        },
        {
          name: '右键菜单 Stage + 恢复横幅刷新恢复 + 广播先到 v5/i4 对照',
          repoId: 'repo-r10-cm-bn-bc',
          repoPath: 'src/r10-cm-bn-bc.ts',
          stageEntry: 'context_menu',
          refreshTrigger: 'banner',
          autoMode: 'broadcast_first_v5_i4',
        },
      ];

      for (const scenario of scenarios) {
        repoStore.reset();
        draftStore.reset();

        const snapV4 = makeSnapshot({
          repoId: scenario.repoId,
          stateVersion: 4,
          indexVersion: 3,
          files: [
            makeFileEntry({
              repoPath: scenario.repoPath,
              indexStatus: 'Unmodified',
              worktreeStatus: 'Modified',
            }),
          ],
        });
        const snapV5 = makeSnapshot({
          repoId: scenario.repoId,
          stateVersion: 5,
          indexVersion: 4,
          files: [
            makeFileEntry({
              repoPath: scenario.repoPath,
              indexStatus: 'Modified',
              worktreeStatus: 'Modified',
            }),
          ],
        });
        const expectedRecoverySnap =
          scenario.autoMode === 'same_v4_i3' ? snapV4 : snapV5;
        const refs = makeUpstreamRefTree(
          scenario.repoId,
          expectedRecoverySnap.stateVersion,
          snapV4.headOid ?? undefined,
        );

        const autoSnapADeferred = createDeferred<RepoSnapshot>();
        const manualSnapBDeferred = createDeferred<RepoSnapshot>();
        let snapshotCallCount = 0;
        let stagePathsIpcCount = 0;

        setIpcTransportAdapter({
          async invoke<T>(
            command: string,
            args?: Record<string, unknown>,
          ): Promise<T> {
            if (command === IPC_COMMANDS.PING) {
              const req = args?.request as { nonce?: string } | undefined;
              return {
                pong: 'pong',
                nonce: req?.nonce ?? '',
                serverTimeMs: Date.now(),
              } as T;
            }
            if (command === IPC_COMMANDS.APP_BOOTSTRAP) {
              return {
                platform: 'macos',
                appVersion: '0.1.0',
                isolatedMode: false,
                thresholds: {
                  maxDiffLines: 10000,
                  maxDiffBytes: 2 * 1024 * 1024,
                  maxLineChars: 4000,
                  chunkLines: 400,
                  chunkBytes: 128 * 1024,
                },
              } as T;
            }
            if (command === IPC_COMMANDS.ACTION_DISPATCH) {
              const actionId = String(args?.actionId ?? '');
              if (actionId === 'ai.secret.status') {
                return { configured: false, activeConfigVersion: 0 } as T;
              }
              if (actionId.startsWith('window.bound_repo_snapshot')) {
                return { bound: false, snapshot: null } as T;
              }
              return { ok: true } as T;
            }
            if (command === IPC_COMMANDS.BOOKMARKS_LIST) {
              return {
                schemaVersion: 1,
                folders: [],
                bookmarks: [],
                recentRepos: [],
              } as T;
            }
            if (command === IPC_COMMANDS.REPO_LIST_REFS) {
              return refs as T;
            }
            if (command === IPC_COMMANDS.REPO_GET_DIFF) {
              const req = args?.request as DiffRequest;
              return makeTextDiff({
                repoId: req.repoId,
                repoPath: req.repoPath,
                basis: req.basis,
                stateVersion: req.stateVersion,
                indexVersion: req.indexVersion,
                requestId: req.requestId ?? 'req-r10-diff',
                sourceFingerprint: `sha256:fp-${scenario.repoId}`,
              }) as T;
            }
            if (command === IPC_COMMANDS.REPO_STAGE_PATHS) {
              stagePathsIpcCount += 1;
              if (stagePathsIpcCount === 1) {
                throw {
                  code: 'IoError',
                  message: `Stage succeeded but post-write rescan failed (${scenario.name})`,
                  retryable: true,
                  details: {
                    needsRecovery: true,
                    writeSucceeded: true,
                    rescanError: 'post-write rescan failed',
                  },
                  latestStateVersion: 5,
                  latestIndexVersion: 4,
                } satisfies CommandError;
              }
              return makeSnapshot({
                ...expectedRecoverySnap,
                stateVersion: expectedRecoverySnap.stateVersion + 1,
                indexVersion: expectedRecoverySnap.indexVersion + 1,
              }) as T;
            }
            if (command === IPC_COMMANDS.REPO_GET_SNAPSHOT) {
              snapshotCallCount += 1;
              if (snapshotCallCount === 1) {
                return (await autoSnapADeferred.promise) as T;
              }
              if (snapshotCallCount === 2) {
                return (await manualSnapBDeferred.promise) as T;
              }
              return makeSnapshot({
                ...expectedRecoverySnap,
                files: [...expectedRecoverySnap.files],
              }) as T;
            }
            return expectedRecoverySnap as T;
          },
        });

        const gen = repoStore.selectRepo(scenario.repoId);
        repoStore.applySnapshot(snapV4, { generation: gen });

        const appRoot = host.createHostRoot();
        const mountedApp = mount(ClientApp, {
          target: appRoot,
          renderer: host.renderer,
          props: { windowLabel: 'main' },
        });
        await flushMicrotasks(20);
        flushSync();

        const triggerManualRefresh = async (): Promise<void> => {
          if (scenario.refreshTrigger === 'toolbar') {
            host.dispatchEvent(
              host.findByTestId(appRoot, 'toolbar-btn-refresh')!,
              'click',
            );
          } else {
            host.dispatchEvent(
              host.findByTestId(appRoot, 'branch-recovery-refresh-btn')!,
              'click',
            );
          }
          await flushMicrotasks(12);
          flushSync();
        };

        const assertLockedAndStageIpcStaysOne = async (): Promise<void> => {
          expect(
            host.findByTestId(appRoot, 'branch-recovery-banner'),
          ).not.toBeNull();
          expect(
            host
              .findByTestId(appRoot, 'file-list-stage-all')
              ?.getAttribute('disabled'),
          ).not.toBeNull();

          // 1. 直接点击 Stage All 按钮
          host.dispatchEvent(
            host.findByTestId(appRoot, 'file-list-stage-all')!,
            'click',
          );
          // 2. 通过全局动作系统派发 working_copy.stage_all
          await actionsStore.dispatchAction('working_copy.stage_all', {
            focusScope: 'file_list',
            isTextInputFocused: false,
            hasRepo: true,
            hasSelection: true,
            hasStagedChanges: false,
            hasUnstagedChanges: true,
            hasActiveOperation: false,
            hasUpstream: true,
            isBusy: false,
          });
          // 3. 右键菜单打开并确认 Stage 项保持禁用，点击绝不发出第 2 次 IPC
          const row = host.findByTestId(appRoot, 'file-list-file-row')!;
          host.dispatchEvent(row, 'contextmenu', { clientX: 24, clientY: 36 });
          flushSync();
          const menuStageBtn = host.findByTestId(
            appRoot,
            'file-menu-action-stage',
          );
          expect(menuStageBtn?.getAttribute('disabled')).not.toBeNull();
          if (menuStageBtn !== null) {
            host.dispatchEvent(menuStageBtn, 'click');
          }
          await flushMicrotasks(12);
          flushSync();
          expect(stagePathsIpcCount).toBe(1);
        };

        // 1. 触发初始 Stage（Stage All 或右键菜单 Stage），返回 needsRecovery=true, writeSucceeded=true，挂起自动补偿快照 A
        if (scenario.stageEntry === 'stage_all') {
          host.dispatchEvent(
            host.findByTestId(appRoot, 'file-list-stage-all')!,
            'click',
          );
        } else {
          const row = host.findByTestId(appRoot, 'file-list-file-row')!;
          host.dispatchEvent(row, 'contextmenu', { clientX: 20, clientY: 28 });
          flushSync();
          host.dispatchEvent(
            host.findByTestId(appRoot, 'file-menu-action-stage')!,
            'click',
          );
        }
        await flushMicrotasks(20);
        flushSync();
        expect(stagePathsIpcCount).toBe(1);
        expect(snapshotCallCount).toBe(1);
        expect(
          host.findByTestId(appRoot, 'branch-recovery-banner'),
        ).not.toBeNull();

        // 2. 触发手动刷新 B（工具栏 Refresh 或恢复横幅「刷新恢复」），推进 refreshAttemptSeq=1 并挂起 B
        await triggerManualRefresh();
        expect(snapshotCallCount).toBe(2);

        // 3. 在 B 挂起期间先释放旧自动补偿 A（含广播先到对照）
        if (scenario.autoMode === 'broadcast_first_v5_i4') {
          emitLocalIpcEvent({
            eventName: 'turret:repo-snapshot-updated',
            repoId: scenario.repoId,
            stateVersion: snapV5.stateVersion,
            seq: snapV5.stateVersion,
            payload: { snapshot: snapV5 },
          });
          await flushMicrotasks(12);
          flushSync();
          expect(repoStore.snapshot?.stateVersion).toBe(5);
          expect(repoStore.snapshot?.indexVersion).toBe(4);
          autoSnapADeferred.resolve(snapV5);
        } else if (scenario.autoMode === 'upgraded_v5_i4') {
          autoSnapADeferred.resolve(snapV5);
        } else {
          autoSnapADeferred.resolve(snapV4);
        }
        await flushMicrotasks(24);
        flushSync();

        // 若 A 为升版 v5/i4（或广播先到 v5/i4），真实快照已被接纳保留，但恢复锁绝不可解除
        if (scenario.autoMode !== 'same_v4_i3') {
          expect(repoStore.snapshot?.stateVersion).toBe(5);
          expect(repoStore.snapshot?.indexVersion).toBe(4);
        }
        await assertLockedAndStageIpcStaysOne();

        // 4. 手动刷新 B 失败抛错 -> 恢复锁必须继续保持生效，Stage IPC 累计仍严格为 1
        manualSnapBDeferred.reject({
          code: 'IoError',
          message: 'manual refresh B failed while git status errored',
          retryable: true,
          details: null,
        } satisfies CommandError);
        await flushMicrotasks(24);
        flushSync();
        await assertLockedAndStageIpcStaysOne();

        // 5. 发起新的有效手动刷新 C -> 成功接纳并干净解锁，随后 Stage 正常发出第 2 次 IPC
        if (scenario.refreshTrigger === 'toolbar') {
          await new Promise((resolve) => setTimeout(resolve, 95));
        }
        await triggerManualRefresh();
        await flushMicrotasks(16);
        flushSync();
        expect(snapshotCallCount).toBe(3);
        expect(host.findByTestId(appRoot, 'branch-recovery-banner')).toBeNull();
        expect(
          host
            .findByTestId(appRoot, 'file-list-stage-all')
            ?.getAttribute('disabled'),
        ).toBeNull();

        if (scenario.stageEntry === 'stage_all') {
          host.dispatchEvent(
            host.findByTestId(appRoot, 'file-list-stage-all')!,
            'click',
          );
        } else {
          const row = host.findByTestId(appRoot, 'file-list-file-row')!;
          host.dispatchEvent(row, 'contextmenu', { clientX: 20, clientY: 28 });
          flushSync();
          host.dispatchEvent(
            host.findByTestId(appRoot, 'file-menu-action-stage')!,
            'click',
          );
        }
        await flushMicrotasks(16);
        flushSync();
        expect(stagePathsIpcCount).toBe(2);

        unmount(mountedApp);
      }
    } finally {
      restoreGlobals();
    }
  });

  it('R9-P1-01（生产主壳管线、无更新手动刷新对照与状态机直测）：校验 canStageWorkingCopyNow === false、refreshRepoForM12 返回 ok:false/superseded:true、无更新手动刷新时自动补偿正常解锁，以及普通锁与 Diff 锁统一服从 refreshAttemptSeq 与切仓清理', async () => {
    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    try {
      // === 场景 1：生产主壳管线直测（验证 canStageWorkingCopyNow === false 与 refreshRepoForM12 不再越权清锁）===
      {
        repoStore.reset();
        draftStore.reset();
        const repoId = 'repo-r10-pipeline-guard';
        const repoPath = 'src/r10-pipeline-guard.ts';
        const snapV4 = makeSnapshot({
          repoId,
          stateVersion: 4,
          indexVersion: 3,
          files: [
            makeFileEntry({
              repoPath,
              indexStatus: 'Unmodified',
              worktreeStatus: 'Modified',
            }),
          ],
        });
        const snapV5 = makeSnapshot({
          repoId,
          stateVersion: 5,
          indexVersion: 4,
          files: [
            makeFileEntry({
              repoPath,
              indexStatus: 'Modified',
              worktreeStatus: 'Modified',
            }),
          ],
        });

        const autoSnapADeferred = createDeferred<RepoSnapshot>();
        const manualSnapBDeferred = createDeferred<RepoSnapshot>();
        let snapshotCalls = 0;
        let stageCalls = 0;

        setIpcTransportAdapter({
          async invoke<T>(command: string): Promise<T> {
            if (command === IPC_COMMANDS.REPO_STAGE_PATHS) {
              stageCalls += 1;
              if (stageCalls === 1) {
                throw {
                  code: 'IoError',
                  message: 'stage write succeeded but rescan failed',
                  retryable: true,
                  details: {
                    needsRecovery: true,
                    writeSucceeded: true,
                    rescanError: 'rescan failed',
                  },
                  latestStateVersion: 5,
                  latestIndexVersion: 4,
                } satisfies CommandError;
              }
              return makeSnapshot({
                ...snapV5,
                stateVersion: 6,
                indexVersion: 5,
              }) as T;
            }
            return snapV5 as T;
          },
        });

        const harness = createProductionShellTestHarness({
          invokeRefreshRepoSnapshot: async () => {
            snapshotCalls += 1;
            if (snapshotCalls === 1) {
              return await autoSnapADeferred.promise;
            }
            if (snapshotCalls === 2) {
              return await manualSnapBDeferred.promise;
            }
            return makeSnapshot({ ...snapV5, files: [...snapV5.files] });
          },
        });

        const gen = repoStore.selectRepo(repoId);
        repoStore.applySnapshot(snapV4, { generation: gen });
        expect(harness.shellDerived.canStageWorkingCopyNow).toBe(true);

        // 触发 Stage 失败建立普通工作副本恢复锁（requiresDiffConfirmation: false）并挂起自动补偿 A
        await expect(
          harness.repoWrite.runStageOrUnstagePaths('stage', [repoPath], {
            callerHandlesRecoveryRefresh: true,
          }),
        ).rejects.toMatchObject({ code: 'IoError' });
        expect(stageCalls).toBe(1);
        expect(harness.shellDerived.activeRepoNeedsRecovery).toBe(true);
        expect(harness.shellDerived.activeRepoRequiresDiffConfirmation).toBe(
          false,
        );
        expect(harness.shellDerived.canStageWorkingCopyNow).toBe(false);

        const autoCompPromise = harness.workingCopyM12.refreshRepoForM12({
          repoId,
          selectionGeneration: gen,
        });
        await flushMicrotasks(6);
        expect(snapshotCalls).toBe(1);

        // 发起手动刷新 B（推进 refreshAttemptSeq 至 1）并挂起
        const manualBPromise = harness.repoSnapshot.handleRefreshRepo(repoId);
        await flushMicrotasks(6);
        expect(snapshotCalls).toBe(2);
        expect(harness.shellDerived.activeRepoRefreshAttemptSeq).toBe(1);

        // 先释放自动补偿 A 返回升版 v5/i4 -> 保留快照但绝不解锁、绝不推进 refreshSuccessSeq、绝不返回 ok:true
        autoSnapADeferred.resolve(snapV5);
        const autoOutcome = await autoCompPromise;
        expect(autoOutcome.ok).toBe(false);
        expect(autoOutcome.superseded).toBe(true);
        expect(repoStore.snapshot?.stateVersion).toBe(5);
        expect(repoStore.snapshot?.indexVersion).toBe(4);
        expect(harness.repoOperationState.isRepoNeedsRecovery(repoId, gen)).toBe(
          true,
        );
        expect(harness.shellDerived.activeRepoNeedsRecovery).toBe(true);
        expect(harness.shellDerived.canStageWorkingCopyNow).toBe(false);
        expect(harness.shellDerived.activeRepoRefreshSuccessSeq).toBe(0);

        await expect(
          harness.repoWrite.runStageOrUnstagePaths('stage', [repoPath]),
        ).rejects.toMatchObject({
          code: 'StaleState',
          details: { blockedByRecoveryLock: true },
        });
        expect(stageCalls).toBe(1);

        // 释放手动刷新 B 失败 -> 继续持锁、canStageWorkingCopyNow === false、Stage IPC 仍为 1
        manualSnapBDeferred.reject({
          code: 'IoError',
          message: 'manual refresh B failed',
          retryable: true,
          details: null,
        } satisfies CommandError);
        await expect(manualBPromise).rejects.toMatchObject({ code: 'IoError' });
        expect(harness.repoOperationState.isRepoNeedsRecovery(repoId, gen)).toBe(
          true,
        );
        expect(harness.shellDerived.canStageWorkingCopyNow).toBe(false);
        expect(stageCalls).toBe(1);

        // 发起新的有效手动刷新 C -> 成功接纳后干净解锁并恢复 Stage 能力
        const refreshedC = await harness.repoSnapshot.handleRefreshRepo(repoId);
        expect(refreshedC).toBeDefined();
        harness.repoSnapshot.handleIncomingSnapshot(refreshedC!);
        expect(harness.repoOperationState.isRepoNeedsRecovery(repoId, gen)).toBe(
          false,
        );
        expect(harness.shellDerived.activeRepoNeedsRecovery).toBe(false);
        expect(harness.shellDerived.canStageWorkingCopyNow).toBe(true);
        expect(harness.shellDerived.activeRepoRefreshSuccessSeq).toBe(1);

        await harness.repoWrite.runStageOrUnstagePaths('stage', [repoPath]);
        expect(stageCalls).toBe(2);
      }

      // === 场景 2：对照测试 —— 无更新手动刷新时，Stage All 与右键菜单 Stage 的自动补偿均正常解锁 ===
      {
        const ClientApp = await compileClientSvelteComponent<
          Record<string, unknown>
        >('src/App.svelte', host.renderer);

        for (const entryKind of ['stage_all', 'context_menu'] as const) {
          repoStore.reset();
          draftStore.reset();
          const repoId = `repo-r10-normal-auto-${entryKind}`;
          const repoPath = `src/r10-normal-auto-${entryKind}.ts`;
          const snapV4 = makeSnapshot({
            repoId,
            stateVersion: 4,
            indexVersion: 3,
            files: [
              makeFileEntry({
                repoPath,
                indexStatus: 'Unmodified',
                worktreeStatus: 'Modified',
              }),
            ],
          });
          const snapV5 = makeSnapshot({
            repoId,
            stateVersion: 5,
            indexVersion: 4,
            files: [
              makeFileEntry({
                repoPath,
                indexStatus: 'Modified',
                worktreeStatus: 'Modified',
              }),
            ],
          });
          const refsV5 = makeUpstreamRefTree(repoId, 5, snapV4.headOid ?? undefined);
          const autoSnapDeferred = createDeferred<RepoSnapshot>();
          let stageCalls = 0;

          setIpcTransportAdapter({
            async invoke<T>(
              command: string,
              args?: Record<string, unknown>,
            ): Promise<T> {
              if (command === IPC_COMMANDS.PING) {
                const req = args?.request as { nonce?: string } | undefined;
                return {
                  pong: 'pong',
                  nonce: req?.nonce ?? '',
                  serverTimeMs: Date.now(),
                } as T;
              }
              if (command === IPC_COMMANDS.APP_BOOTSTRAP) {
                return {
                  platform: 'macos',
                  appVersion: '0.1.0',
                  isolatedMode: false,
                  thresholds: {
                    maxDiffLines: 10000,
                    maxDiffBytes: 2 * 1024 * 1024,
                    maxLineChars: 4000,
                    chunkLines: 400,
                    chunkBytes: 128 * 1024,
                  },
                } as T;
              }
              if (command === IPC_COMMANDS.ACTION_DISPATCH) {
                const actionId = String(args?.actionId ?? '');
                if (actionId === 'ai.secret.status') {
                  return { configured: false, activeConfigVersion: 0 } as T;
                }
                if (actionId.startsWith('window.bound_repo_snapshot')) {
                  return { bound: false, snapshot: null } as T;
                }
                return { ok: true } as T;
              }
              if (command === IPC_COMMANDS.BOOKMARKS_LIST) {
                return {
                  schemaVersion: 1,
                  folders: [],
                  bookmarks: [],
                  recentRepos: [],
                } as T;
              }
              if (command === IPC_COMMANDS.REPO_LIST_REFS) {
                return refsV5 as T;
              }
              if (command === IPC_COMMANDS.REPO_GET_DIFF) {
                const req = args?.request as DiffRequest;
                return makeTextDiff({
                  repoId: req.repoId,
                  repoPath: req.repoPath,
                  basis: req.basis,
                  stateVersion: req.stateVersion,
                  indexVersion: req.indexVersion,
                  requestId: req.requestId ?? 'req-r10-ctrl-diff',
                  sourceFingerprint: `sha256:fp-${repoId}`,
                }) as T;
              }
              if (command === IPC_COMMANDS.REPO_STAGE_PATHS) {
                stageCalls += 1;
                if (stageCalls === 1) {
                  throw {
                    code: 'IoError',
                    message: 'stage write succeeded but rescan failed (control)',
                    retryable: true,
                    details: {
                      needsRecovery: true,
                      writeSucceeded: true,
                      rescanError: 'rescan failed',
                    },
                    latestStateVersion: 5,
                    latestIndexVersion: 4,
                  } satisfies CommandError;
                }
                return makeSnapshot({
                  ...snapV5,
                  stateVersion: 6,
                  indexVersion: 5,
                }) as T;
              }
              if (command === IPC_COMMANDS.REPO_GET_SNAPSHOT) {
                return (await autoSnapDeferred.promise) as T;
              }
              return snapV5 as T;
            },
          });

          const gen = repoStore.selectRepo(repoId);
          repoStore.applySnapshot(snapV4, { generation: gen });

          const appRoot = host.createHostRoot();
          const mountedApp = mount(ClientApp, {
            target: appRoot,
            renderer: host.renderer,
            props: { windowLabel: 'main' },
          });
          await flushMicrotasks(20);
          flushSync();

          if (entryKind === 'stage_all') {
            host.dispatchEvent(
              host.findByTestId(appRoot, 'file-list-stage-all')!,
              'click',
            );
          } else {
            host.dispatchEvent(
              host.findByTestId(appRoot, 'file-list-file-row')!,
              'click',
            );
            const row = host.findByTestId(appRoot, 'file-list-file-row')!;
            host.dispatchEvent(row, 'contextmenu', { clientX: 20, clientY: 28 });
            flushSync();
            host.dispatchEvent(
              host.findByTestId(appRoot, 'file-menu-action-stage')!,
              'click',
            );
          }
          await flushMicrotasks(20);
          flushSync();
          expect(stageCalls).toBe(1);
          expect(
            host.findByTestId(appRoot, 'branch-recovery-banner'),
          ).not.toBeNull();

          // 无任何更新手动刷新，直接释放自动补偿返回 v5/i4 -> 正常解锁
          autoSnapDeferred.resolve(snapV5);
          await flushMicrotasks(24);
          flushSync();
          expect(host.findByTestId(appRoot, 'branch-recovery-banner')).toBeNull();
          expect(
            host
              .findByTestId(appRoot, 'file-list-stage-all')
              ?.getAttribute('disabled'),
          ).toBeNull();

          host.dispatchEvent(
            host.findByTestId(appRoot, 'file-list-stage-all')!,
            'click',
          );
          await flushMicrotasks(12);
          expect(stageCalls).toBe(2);

          unmount(mountedApp);
        }
      }

      // === 场景 3：createRepoOperationState 直测 —— 普通锁与 Diff 锁统一校验 refreshAttemptSeq，同时保留切仓清理路径 ===
      {
        repoStore.reset();
        const opState = createRepoOperationState();
        const directRepoId = 'repo-r10-normal-lock-attempt-guard';
        const directGen = repoStore.selectRepo(directRepoId);
        const lockSeq = opState.markRepoNeedsRecovery(
          directRepoId,
          '普通工作副本写后重扫失败',
          {
            scope: 'working_copy',
            generation: directGen,
            requiresDiffConfirmation: false,
          },
        );
        expect(opState.isRepoNeedsRecovery(directRepoId, directGen)).toBe(true);
        expect(
          opState.isWorkingCopyDiffConfirmationRequired(
            directRepoId,
            directGen,
          ),
        ).toBe(false);

        const attempt1 = opState.beginRepoRefreshAttempt(
          directRepoId,
          directGen,
        );
        expect(attempt1).toBe(1);

        // 缺失 confirmedRefreshAttemptSeq -> 拒清普通工作副本锁
        expect(
          opState.clearRepoNeedsRecovery(directRepoId, {
            scope: 'working_copy',
            generation: directGen,
            minLockSeq: lockSeq,
          }),
        ).toBe(false);
        expect(opState.isRepoNeedsRecovery(directRepoId, directGen)).toBe(true);

        // 过期 confirmedRefreshAttemptSeq（0 < 1）-> 拒清普通工作副本锁
        expect(
          opState.clearRepoNeedsRecovery(directRepoId, {
            scope: 'working_copy',
            generation: directGen,
            minLockSeq: lockSeq,
            confirmedRefreshAttemptSeq: 0,
          }),
        ).toBe(false);
        expect(opState.isRepoNeedsRecovery(directRepoId, directGen)).toBe(true);

        // 声明 requireSnapshotRefreshConfirmed: true 但尚未经 recordRepoRefreshAccepted 确认 -> 拒清普通工作副本锁
        expect(
          opState.clearRepoNeedsRecovery(directRepoId, {
            scope: 'working_copy',
            generation: directGen,
            lockSeq,
            diffConfirmed: false,
            confirmedRefreshAttemptSeq: attempt1,
            requireSnapshotRefreshConfirmed: true,
          }),
        ).toBe(false);
        expect(opState.isRepoNeedsRecovery(directRepoId, directGen)).toBe(true);

        // 过期或未携带 minRefreshAttemptSeq 的 recordRepoRefreshAccepted -> 绝不推进代次或解锁
        expect(
          opState.recordRepoRefreshAccepted(directRepoId, directGen, {
            minLockSeq: lockSeq,
            minRefreshAttemptSeq: 0,
          }),
        ).toBe(0);
        expect(
          opState.recordRepoRefreshAccepted(directRepoId, directGen, {
            minLockSeq: lockSeq,
          }),
        ).toBe(0);
        expect(opState.isRepoNeedsRecovery(directRepoId, directGen)).toBe(true);

        // 最新 attempt1 的快照接纳 -> 推进 refreshSuccessSeq 至 1 并解除普通工作副本锁
        expect(
          opState.recordRepoRefreshAccepted(directRepoId, directGen, {
            minLockSeq: lockSeq,
            minRefreshAttemptSeq: attempt1,
          }),
        ).toBe(1);
        expect(opState.isRepoNeedsRecovery(directRepoId, directGen)).toBe(false);

        // 切仓/会话变更清理路径（携带当前会话最新 refreshSuccessSeq 与 refreshAttemptSeq）正常清理旧会话普通锁
        opState.markRepoNeedsRecovery(
          directRepoId,
          '切仓前旧会话普通工作副本锁',
          {
            scope: 'working_copy',
            generation: directGen,
            requiresDiffConfirmation: false,
          },
        );
        const attempt2 = opState.beginRepoRefreshAttempt(
          directRepoId,
          directGen,
        );
        expect(
          opState.clearRepoNeedsRecovery(directRepoId, {
            scope: 'working_copy',
            generation: directGen,
            diffConfirmed: true,
            confirmedRefreshSeq: opState.getRepoRefreshSuccessSeq(
              directRepoId,
              directGen,
            ),
            confirmedRefreshAttemptSeq: attempt2,
          }),
        ).toBe(true);
        expect(opState.isRepoNeedsRecovery(directRepoId, directGen)).toBe(false);
      }
    } finally {
      restoreGlobals();
    }
  });
});

describe('12B.3 第 11 轮单点收口回归（R10-P1-01：Diff 恢复严禁跨批次混用 refreshSuccessSeq 与 refreshAttemptSeq 提前清锁）', () => {
  it('R10-P1-01（完整 App.svelte 全部 8 个复现场景）：B 接纳同版 v4/i3 与 Hunk 返回前先广播 v5/i4 后 B 接纳同版 × C 挂起/失败 × 切换 Staged/外部升版广播，返回合法新 Diff 后恢复横幅仍在、Stage All 仍禁用且 Stage IPC 为 0，随后新有效手动刷新确认新 Diff 后正常解锁', async () => {
    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    try {
      const ClientApp = await compileClientSvelteComponent<
        Record<string, unknown>
      >('src/App.svelte', host.renderer);

      const scenarios = [
        {
          id: 'v4-c-pending-staged',
          hunkPreBroadcast: false,
          refreshCOutcome: 'pending' as const,
          triggerKind: 'switch_staged' as const,
        },
        {
          id: 'v4-c-pending-broadcast',
          hunkPreBroadcast: false,
          refreshCOutcome: 'pending' as const,
          triggerKind: 'external_broadcast' as const,
        },
        {
          id: 'v4-c-error-staged',
          hunkPreBroadcast: false,
          refreshCOutcome: 'error' as const,
          triggerKind: 'switch_staged' as const,
        },
        {
          id: 'v4-c-error-broadcast',
          hunkPreBroadcast: false,
          refreshCOutcome: 'error' as const,
          triggerKind: 'external_broadcast' as const,
        },
        {
          id: 'v5pre-c-pending-staged',
          hunkPreBroadcast: true,
          refreshCOutcome: 'pending' as const,
          triggerKind: 'switch_staged' as const,
        },
        {
          id: 'v5pre-c-pending-broadcast',
          hunkPreBroadcast: true,
          refreshCOutcome: 'pending' as const,
          triggerKind: 'external_broadcast' as const,
        },
        {
          id: 'v5pre-c-error-staged',
          hunkPreBroadcast: true,
          refreshCOutcome: 'error' as const,
          triggerKind: 'switch_staged' as const,
        },
        {
          id: 'v5pre-c-error-broadcast',
          hunkPreBroadcast: true,
          refreshCOutcome: 'error' as const,
          triggerKind: 'external_broadcast' as const,
        },
      ] as const;

      for (const scenario of scenarios) {
        repoStore.reset();
        draftStore.reset();
        const repoId = `repo-r11-${scenario.id}`;
        const repoPath = `src/r11-${scenario.id}.ts`;
        const partialEntry = makeFileEntry({
          repoPath,
          indexStatus: 'Modified',
          worktreeStatus: 'Modified',
        });
        const snapV4 = makeSnapshot({
          repoId,
          stateVersion: 4,
          indexVersion: 3,
          files: [partialEntry],
        });
        const snapV5 = makeSnapshot({
          repoId,
          stateVersion: 5,
          indexVersion: 4,
          files: [{ ...partialEntry }],
        });
        const snapV6 = makeSnapshot({
          repoId,
          stateVersion: 6,
          indexVersion: 5,
          files: [{ ...partialEntry }],
        });
        const baseSnapForB = scenario.hunkPreBroadcast ? snapV5 : snapV4;
        const broadcastSnapAfterC = scenario.hunkPreBroadcast ? snapV6 : snapV5;
        const finalSnapForD =
          scenario.triggerKind === 'external_broadcast'
            ? broadcastSnapAfterC
            : baseSnapForB;

        const hunkDeferred = createDeferred<never>();
        const autoSnapADeferred = createDeferred<RepoSnapshot>();
        const manualSnapBDeferred = createDeferred<RepoSnapshot>();
        const manualSnapCDeferred = createDeferred<RepoSnapshot>();
        let holdFinalConfirmDiff = false;
        let finalConfirmDiffDeferred: ReturnType<
          typeof createDeferred<DiffResponse>
        > | null = null;
        const finalConfirmDiffReqs: DiffRequest[] = [];

        let snapshotCallCount = 0;
        let diffFetchCount = 0;
        const diffRequests: DiffRequest[] = [];
        let stagePathsIpcCount = 0;

        setIpcTransportAdapter({
          async invoke<T>(
            command: string,
            args?: Record<string, unknown>,
          ): Promise<T> {
            if (command === IPC_COMMANDS.PING) {
              const req = args?.request as { nonce?: string } | undefined;
              return {
                pong: 'pong',
                nonce: req?.nonce ?? '',
                serverTimeMs: Date.now(),
              } as T;
            }
            if (command === IPC_COMMANDS.APP_BOOTSTRAP) {
              return {
                platform: 'macos',
                appVersion: '0.1.0',
                isolatedMode: false,
                thresholds: {
                  maxDiffLines: 10000,
                  maxDiffBytes: 2 * 1024 * 1024,
                  maxLineChars: 4000,
                  chunkLines: 400,
                  chunkBytes: 128 * 1024,
                },
              } as T;
            }
            if (command === IPC_COMMANDS.ACTION_DISPATCH) {
              const actionId = String(args?.actionId ?? '');
              if (actionId === 'ai.secret.status') {
                return { configured: false, activeConfigVersion: 0 } as T;
              }
              if (actionId.startsWith('window.bound_repo_snapshot')) {
                return { bound: false, snapshot: null } as T;
              }
              return { ok: true } as T;
            }
            if (command === IPC_COMMANDS.BOOKMARKS_LIST) {
              return {
                schemaVersion: 1,
                folders: [],
                bookmarks: [],
                recentRepos: [],
              } as T;
            }
            if (command === IPC_COMMANDS.REPO_LIST_REFS) {
              const activeVer = repoStore.snapshot?.stateVersion ?? 4;
              return makeUpstreamRefTree(
                repoId,
                activeVer,
                snapV4.headOid ?? undefined,
              ) as T;
            }
            if (command === IPC_COMMANDS.REPO_GET_SNAPSHOT) {
              snapshotCallCount += 1;
              if (snapshotCallCount === 1) {
                return (await autoSnapADeferred.promise) as T;
              }
              if (snapshotCallCount === 2) {
                return (await manualSnapBDeferred.promise) as T;
              }
              if (snapshotCallCount === 3) {
                return (await manualSnapCDeferred.promise) as T;
              }
              return makeSnapshot({
                ...finalSnapForD,
                files: finalSnapForD.files.map((item) => ({ ...item })),
              }) as T;
            }
            if (command === IPC_COMMANDS.REPO_GET_DIFF) {
              diffFetchCount += 1;
              const req = args?.request as DiffRequest;
              diffRequests.push(req);
              if (holdFinalConfirmDiff && finalConfirmDiffDeferred !== null) {
                holdFinalConfirmDiff = false;
                finalConfirmDiffReqs.push(req);
                return (await finalConfirmDiffDeferred.promise) as T;
              }
              return makeTextDiff({
                repoId: req.repoId,
                repoPath: req.repoPath,
                basis: req.basis,
                stateVersion: req.stateVersion,
                indexVersion: req.indexVersion,
                requestId: req.requestId ?? `req-r11-${scenario.id}-${diffFetchCount}`,
                sourceFingerprint: `sha256:fp-r11-${scenario.id}-${diffFetchCount}`,
              }) as T;
            }
            if (command === IPC_COMMANDS.REPO_APPLY_HUNK) {
              return (await hunkDeferred.promise) as T;
            }
            if (command === IPC_COMMANDS.REPO_STAGE_PATHS) {
              stagePathsIpcCount += 1;
              return makeSnapshot({
                ...finalSnapForD,
                stateVersion: finalSnapForD.stateVersion + 1,
                indexVersion: finalSnapForD.indexVersion + 1,
              }) as T;
            }
            return finalSnapForD as T;
          },
        });

        const gen = repoStore.selectRepo(repoId);
        repoStore.applySnapshot(snapV4, { generation: gen });

        const appRoot = host.createHostRoot();
        const mountedApp = mount(ClientApp, {
          target: appRoot,
          renderer: host.renderer,
          props: { windowLabel: 'main' },
        });
        await flushMicrotasks(20);
        flushSync();

        const assertLockedAndZeroStageIpc = async (): Promise<void> => {
          expect(
            host.findByTestId(appRoot, 'branch-recovery-banner'),
          ).not.toBeNull();
          const stageAllBtn = host.findByTestId(appRoot, 'file-list-stage-all');
          expect(stageAllBtn?.getAttribute('disabled')).not.toBeNull();
          if (stageAllBtn) {
            host.dispatchEvent(stageAllBtn, 'click');
          }
          await flushMicrotasks(8);
          flushSync();
          expect(stagePathsIpcCount).toBe(0);
        };

        // 1. 选中存在部分暂存变更的文件（v4/i3）并触发 Stage Hunk
        host.dispatchEvent(
          host.findByTestId(appRoot, 'file-list-file-row')!,
          'click',
        );
        await flushMicrotasks(16);
        flushSync();
        expect(diffFetchCount).toBe(1);

        host.dispatchEvent(
          host.findByTestId(appRoot, 'hunk-action-stage-0')!,
          'click',
        );
        await flushMicrotasks(8);
        flushSync();

        // 若为前置广播对照：在 Hunk 返回前先广播 v5/i4
        if (scenario.hunkPreBroadcast) {
          emitLocalIpcEvent({
            eventName: 'turret:repo-snapshot-updated',
            repoId,
            stateVersion: snapV5.stateVersion,
            seq: snapV5.stateVersion,
            payload: { snapshot: snapV5 },
          });
          await flushMicrotasks(16);
          flushSync();
          expect(repoStore.snapshot?.stateVersion).toBe(5);
          expect(repoStore.snapshot?.indexVersion).toBe(4);
        }

        // Hunk 返回 needsRecovery: true -> 建立 Diff 确认锁并挂起自动补偿快照 A
        hunkDeferred.reject({
          code: 'IoError',
          message: `Hunk applied but post-write rescan failed (${scenario.id})`,
          retryable: true,
          details: {
            needsRecovery: true,
            writeSucceeded: true,
            rescanError: 'post-write rescan failed',
          },
          latestStateVersion: baseSnapForB.stateVersion,
          latestIndexVersion: baseSnapForB.indexVersion,
        } satisfies CommandError);
        await flushMicrotasks(20);
        flushSync();
        expect(snapshotCallCount).toBe(1);
        await assertLockedAndZeroStageIpc();

        // 2. 点击工具栏 Refresh 发起手动刷新 B（attempt=1），B 先返回同版快照并被主壳接纳；随后旧 A 作为过期补偿退出
        host.dispatchEvent(
          host.findByTestId(appRoot, 'toolbar-btn-refresh')!,
          'click',
        );
        await flushMicrotasks(12);
        flushSync();
        expect(snapshotCallCount).toBe(2);

        manualSnapBDeferred.resolve(
          makeSnapshot({
            ...baseSnapForB,
            files: baseSnapForB.files.map((item) => ({ ...item })),
          }),
        );
        await flushMicrotasks(20);
        flushSync();

        autoSnapADeferred.resolve(
          makeSnapshot({
            ...baseSnapForB,
            files: baseSnapForB.files.map((item) => ({ ...item })),
          }),
        );
        await flushMicrotasks(20);
        flushSync();
        await assertLockedAndZeroStageIpc();

        // 3. 点击恢复横幅发起新的手动刷新 C（attempt=2），令 C 挂起或返回 IoError（尚未接纳任何快照）
        host.dispatchEvent(
          host.findByTestId(appRoot, 'branch-recovery-refresh-btn')!,
          'click',
        );
        await flushMicrotasks(12);
        flushSync();
        expect(snapshotCallCount).toBe(3);

        if (scenario.refreshCOutcome === 'error') {
          manualSnapCDeferred.reject({
            code: 'IoError',
            message: `manual recovery refresh C failed (${scenario.id})`,
            retryable: true,
            details: null,
          } satisfies CommandError);
          await flushMicrotasks(20);
          flushSync();
        }
        await assertLockedAndZeroStageIpc();

        // 4. 触发干扰动作：点击 Staged 切换 Diff 基准，或接收外部升版快照广播；返回合法新 Diff 后严禁提前清锁
        const diffCountBeforeTrigger = diffFetchCount;
        if (scenario.triggerKind === 'switch_staged') {
          host.dispatchEvent(
            host.findByTestId(appRoot, 'diff-basis-staged')!,
            'click',
          );
          await flushMicrotasks(24);
          flushSync();
          expect(diffFetchCount).toBeGreaterThan(diffCountBeforeTrigger);
          expect(diffRequests.at(-1)?.basis).toBe('Staged');
          expect(
            host
              .findByTestId(appRoot, 'diff-viewer-root')
              ?.getAttribute('data-basis'),
          ).toBe('Staged');
        } else {
          emitLocalIpcEvent({
            eventName: 'turret:repo-snapshot-updated',
            repoId,
            stateVersion: broadcastSnapAfterC.stateVersion,
            seq: broadcastSnapAfterC.stateVersion,
            payload: { snapshot: broadcastSnapAfterC },
          });
          await flushMicrotasks(24);
          flushSync();
          expect(repoStore.snapshot?.stateVersion).toBe(
            broadcastSnapAfterC.stateVersion,
          );
          expect(repoStore.snapshot?.indexVersion).toBe(
            broadcastSnapAfterC.indexVersion,
          );
          expect(diffFetchCount).toBeGreaterThan(diffCountBeforeTrigger);
          expect(diffRequests.at(-1)?.stateVersion).toBe(
            broadcastSnapAfterC.stateVersion,
          );
        }

        // 关键断言：合法新 Diff 返回后，恢复横幅仍在、Stage All 仍禁用且 Stage IPC 为 0
        await assertLockedAndZeroStageIpc();

        // 5. 随后发起新的有效手动刷新 D（attempt=3），成功接纳快照并确认独立新 Diff 后正常解锁
        finalConfirmDiffDeferred = createDeferred<DiffResponse>();
        holdFinalConfirmDiff = true;
        const diffCountBeforeD = diffFetchCount;
        host.dispatchEvent(
          host.findByTestId(appRoot, 'branch-recovery-refresh-btn')!,
          'click',
        );
        await flushMicrotasks(24);
        flushSync();
        expect(snapshotCallCount).toBe(4);
        expect(diffFetchCount).toBe(diffCountBeforeD + 1);
        const finalConfirmDiffReq = finalConfirmDiffReqs.at(-1);
        expect(finalConfirmDiffReq).toBeDefined();

        // 新确认 Diff 尚未落定前，恢复锁仍生效
        await assertLockedAndZeroStageIpc();

        finalConfirmDiffDeferred.resolve(
          makeTextDiff({
            repoId: finalConfirmDiffReq!.repoId,
            repoPath: finalConfirmDiffReq!.repoPath,
            basis: finalConfirmDiffReq!.basis,
            stateVersion: finalConfirmDiffReq!.stateVersion,
            indexVersion: finalConfirmDiffReq!.indexVersion,
            requestId:
              finalConfirmDiffReq!.requestId ?? `req-r11-final-${scenario.id}`,
            sourceFingerprint: `sha256:fp-r11-final-${scenario.id}`,
          }),
        );
        await flushMicrotasks(24);
        flushSync();

        expect(host.findByTestId(appRoot, 'branch-recovery-banner')).toBeNull();
        expect(
          host
            .findByTestId(appRoot, 'file-list-stage-all')
            ?.getAttribute('disabled'),
        ).toBeNull();

        host.dispatchEvent(
          host.findByTestId(appRoot, 'file-list-stage-all')!,
          'click',
        );
        await flushMicrotasks(12);
        flushSync();
        expect(stagePathsIpcCount).toBe(1);

        unmount(mountedApp);
      }
    } finally {
      restoreGlobals();
    }
  });

  it('R10-P1-01（生产主壳状态机与派生透传直测）：最新接纳 (1,1)、最新尝试 attempt=2 时，(1,1) 与混合代次 (1,2) 均严格拒清且 canStageWorkingCopyNow=false；仅 attempt=2 接纳产生 (2,2) 后传入 (2,2) 才允许清锁，同时保留切仓清理与无更新刷新正常解锁', () => {
    repoStore.reset();
    draftStore.reset();
    const repoA = 'repo-r11-direct-atomic-binding-a';
    const repoB = 'repo-r11-direct-atomic-binding-b';
    const snapA = makeSnapshot({
      repoId: repoA,
      stateVersion: 4,
      indexVersion: 3,
      files: [
        makeFileEntry({
          repoPath: 'src/r11-direct.ts',
          indexStatus: 'Modified',
          worktreeStatus: 'Modified',
        }),
      ],
    });
    const harness = createProductionShellTestHarness();
    const opState = harness.repoOperationState;

    const genA = repoStore.selectRepo(repoA);
    repoStore.applySnapshot(snapA, { generation: genA });
    expect(harness.shellDerived.canStageWorkingCopyNow).toBe(true);

    // 1. 建立 Diff 确认锁
    const lockSeq = opState.markRepoNeedsRecovery(
      repoA,
      'Hunk 写后重扫失败待 Diff 确认',
      {
        scope: 'working_copy',
        generation: genA,
        requiresDiffConfirmation: true,
      },
    );
    expect(opState.isRepoNeedsRecovery(repoA, genA)).toBe(true);
    expect(harness.shellDerived.canStageWorkingCopyNow).toBe(false);

    // 2. 发起 attempt=1 并接纳快照 -> 产生原子三元组 (lockSeq, refreshSeq=1, refreshAttemptSeq=1)
    const attempt1 = opState.beginRepoRefreshAttempt(repoA, genA);
    expect(attempt1).toBe(1);
    const success1 = opState.recordRepoRefreshAccepted(repoA, genA, {
      minLockSeq: lockSeq,
      minRefreshAttemptSeq: attempt1,
    });
    expect(success1).toBe(1);
    expect(opState.getRepoAcceptedRefreshBinding(repoA, genA)).toEqual({
      generation: genA,
      lockSeq,
      refreshSeq: 1,
      refreshAttemptSeq: 1,
    });
    expect(harness.shellDerived.activeRepoRefreshSuccessSeq).toBe(1);
    expect(harness.shellDerived.activeRepoRefreshAttemptSeq).toBe(1);
    expect(harness.shellDerived.activeRepoAcceptedRefreshAttemptSeq).toBe(1);
    expect(
      harness.slotBindings.diffViewerProps.acceptedRefreshAttemptGeneration,
    ).toBe(1);
    expect(harness.slotBindings.diffViewerProps.acceptedRefreshBinding).toEqual({
      generation: genA,
      lockSeq,
      refreshSeq: 1,
      refreshAttemptSeq: 1,
    });

    // 3. 发起新手动刷新尝试 attempt=2（尚未接纳快照）-> 立即作废此前批次确认资格，保留恢复锁
    const attempt2 = opState.beginRepoRefreshAttempt(repoA, genA);
    expect(attempt2).toBe(2);
    expect(harness.shellDerived.activeRepoRefreshAttemptSeq).toBe(2);
    expect(harness.shellDerived.activeRepoRefreshSuccessSeq).toBe(1);
    expect(harness.shellDerived.activeRepoAcceptedRefreshAttemptSeq).toBe(1);
    expect(
      harness.slotBindings.diffViewerProps.acceptedRefreshAttemptGeneration,
    ).toBe(1);
    expect(opState.isRepoNeedsRecovery(repoA, genA)).toBe(true);
    expect(harness.shellDerived.canStageWorkingCopyNow).toBe(false);

    // 3a. 传入旧批次 (1, 1) -> 严格拒清
    expect(
      opState.clearRepoNeedsRecovery(repoA, {
        scope: 'working_copy',
        generation: genA,
        lockSeq,
        diffConfirmed: true,
        confirmedRefreshSeq: 1,
        confirmedRefreshAttemptSeq: 1,
        requireSnapshotRefreshConfirmed: true,
      }),
    ).toBe(false);
    expect(opState.isRepoNeedsRecovery(repoA, genA)).toBe(true);
    expect(harness.shellDerived.canStageWorkingCopyNow).toBe(false);

    // 3b. 直接传入混合代次 (1, 2)（含 requireSnapshotRefreshConfirmed: true 与省略两种形态）-> 必须严格拒清
    expect(
      opState.clearRepoNeedsRecovery(repoA, {
        scope: 'working_copy',
        generation: genA,
        lockSeq,
        diffConfirmed: true,
        confirmedRefreshSeq: 1,
        confirmedRefreshAttemptSeq: 2,
        requireSnapshotRefreshConfirmed: true,
      }),
    ).toBe(false);
    expect(
      opState.clearRepoNeedsRecovery(repoA, {
        scope: 'working_copy',
        generation: genA,
        lockSeq,
        diffConfirmed: true,
        confirmedRefreshSeq: 1,
        confirmedRefreshAttemptSeq: 2,
      }),
    ).toBe(false);
    expect(opState.isRepoNeedsRecovery(repoA, genA)).toBe(true);
    expect(harness.shellDerived.canStageWorkingCopyNow).toBe(false);

    // 3c. 经 DiffViewer 槽位回调传入混合代次 (1, 2) -> 同样严格拒清
    harness.slotBindings.diffViewerProps.onRecoveryBlockChange({
      repoId: repoA,
      selectionGeneration: genA,
      blocked: false,
      reason: null,
      lockSeq,
      diffConfirmed: true,
      confirmedRefreshSeq: 1,
      confirmedRefreshAttemptSeq: 2,
    });
    expect(opState.isRepoNeedsRecovery(repoA, genA)).toBe(true);
    expect(harness.shellDerived.canStageWorkingCopyNow).toBe(false);

    // 3d. 在当前活跃会话上尝试借 sessionCleanup 绕过 -> 严禁清理活跃会话锁
    expect(
      opState.clearRepoNeedsRecovery(repoA, {
        scope: 'working_copy',
        generation: genA,
        sessionCleanup: true,
      }),
    ).toBe(false);
    expect(opState.isRepoNeedsRecovery(repoA, genA)).toBe(true);
    expect(harness.shellDerived.canStageWorkingCopyNow).toBe(false);

    // 3e. 旧批次 attempt=1 的迟到快照接纳 -> 拒收，不推进 refreshSuccessSeq
    expect(
      opState.recordRepoRefreshAccepted(repoA, genA, {
        minLockSeq: lockSeq,
        minRefreshAttemptSeq: attempt1,
      }),
    ).toBe(1);
    expect(opState.getRepoAcceptedRefreshBinding(repoA, genA)).toEqual({
      generation: genA,
      lockSeq,
      refreshSeq: 1,
      refreshAttemptSeq: 1,
    });

    // 4. 最新尝试 attempt=2 真正接纳快照产生 (2, 2)
    const success2 = opState.recordRepoRefreshAccepted(repoA, genA, {
      minLockSeq: lockSeq,
      minRefreshAttemptSeq: attempt2,
    });
    expect(success2).toBe(2);
    expect(opState.getRepoAcceptedRefreshBinding(repoA, genA)).toEqual({
      generation: genA,
      lockSeq,
      refreshSeq: 2,
      refreshAttemptSeq: 2,
    });
    expect(harness.shellDerived.activeRepoAcceptedRefreshAttemptSeq).toBe(2);

    // 错配 (1, 2) 与 (2, 1) 均拒清
    expect(
      opState.clearRepoNeedsRecovery(repoA, {
        scope: 'working_copy',
        generation: genA,
        lockSeq,
        diffConfirmed: true,
        confirmedRefreshSeq: 1,
        confirmedRefreshAttemptSeq: 2,
        requireSnapshotRefreshConfirmed: true,
      }),
    ).toBe(false);
    expect(
      opState.clearRepoNeedsRecovery(repoA, {
        scope: 'working_copy',
        generation: genA,
        lockSeq,
        diffConfirmed: true,
        confirmedRefreshSeq: 2,
        confirmedRefreshAttemptSeq: 1,
        requireSnapshotRefreshConfirmed: true,
      }),
    ).toBe(false);
    expect(harness.shellDerived.canStageWorkingCopyNow).toBe(false);

    // 精确匹配 (2, 2) -> 允许清锁并恢复 canStageWorkingCopyNow
    expect(
      opState.clearRepoNeedsRecovery(repoA, {
        scope: 'working_copy',
        generation: genA,
        lockSeq,
        diffConfirmed: true,
        confirmedRefreshSeq: 2,
        confirmedRefreshAttemptSeq: 2,
        requireSnapshotRefreshConfirmed: true,
      }),
    ).toBe(true);
    expect(opState.isRepoNeedsRecovery(repoA, genA)).toBe(false);
    expect(harness.shellDerived.canStageWorkingCopyNow).toBe(true);

    // 5. 对照 1：无更新刷新时（经 A→B→A 获得干净新会话代次，latestAttemptSeq=0），自动补偿接纳并确认 Diff 正常解锁
    repoStore.selectRepo(repoB);
    const genA2 = repoStore.selectRepo(repoA);
    expect(genA2).not.toBe(genA);
    repoStore.applySnapshot(snapA, { generation: genA2 });
    const lockSeqNoManual = opState.markRepoNeedsRecovery(
      repoA,
      '无手动刷新时自动补偿 Diff 确认锁',
      {
        scope: 'working_copy',
        generation: genA2,
        requiresDiffConfirmation: true,
      },
    );
    const autoSuccess = opState.recordRepoRefreshAccepted(repoA, genA2, {
      minLockSeq: lockSeqNoManual,
      minRefreshAttemptSeq: 0,
    });
    expect(autoSuccess).toBe(1);
    expect(
      opState.clearRepoNeedsRecovery(repoA, {
        scope: 'working_copy',
        generation: genA2,
        lockSeq: lockSeqNoManual,
        diffConfirmed: true,
        confirmedRefreshSeq: autoSuccess,
        confirmedRefreshAttemptSeq: 0,
        requireSnapshotRefreshConfirmed: true,
      }),
    ).toBe(true);
    expect(opState.isRepoNeedsRecovery(repoA, genA2)).toBe(false);

    // 6. 对照 2：切仓/会话变更清理路径在存在挂起新尝试时仍能正常清理已离开旧会话的 Diff 确认锁
    const lockSeqBeforeSwitch = opState.markRepoNeedsRecovery(
      repoA,
      '切仓前旧会话挂起新刷新的 Diff 确认锁',
      {
        scope: 'working_copy',
        generation: genA2,
        requiresDiffConfirmation: true,
      },
    );
    const swAttempt1 = opState.beginRepoRefreshAttempt(repoA, genA2);
    opState.recordRepoRefreshAccepted(repoA, genA2, {
      minLockSeq: lockSeqBeforeSwitch,
      minRefreshAttemptSeq: swAttempt1,
    });
    opState.beginRepoRefreshAttempt(repoA, genA2);
    expect(opState.isRepoNeedsRecovery(repoA, genA2)).toBe(true);

    // 切换到 repoB 后，允许经 sessionCleanup 清理已离开的 repoA(genA2) 遗留锁
    repoStore.selectRepo(repoB);
    expect(
      opState.clearRepoNeedsRecovery(repoA, {
        scope: 'working_copy',
        generation: genA2,
        sessionCleanup: true,
      }),
    ).toBe(true);
    expect(opState.isRepoNeedsRecovery(repoA, genA2)).toBe(false);
  });
});
