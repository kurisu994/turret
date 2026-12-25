// UI-5（工作区与提交）端到端 UI 回归测试：
// 覆盖：
// 1. 工作区文件列表树形/扁平视图切换、目录与文件三态半选（indeterminate / aria-checked="mixed"）、点击目录精准暂存/撤暂存、提交选区计数一致性与失败不伪造勾选；
// 2. 双基准 Diff 预览（Staged: Index vs HEAD 将纳入本次提交 vs Unstaged: Worktree vs Index 仅在工作区）、双侧半选徽章、空态一键切换基准及快切基准防旧请求抢占；
// 3. 提交表单分层输入、Body 展开/收起、原生 <input>/<textarea> 撤销栈保护（用户输入/快照刷新/Hook 拒绝期间 0 次覆写 DOM value）、Hook 拒绝阶段反馈（pre-commit 修改 Index / commit-msg）与绝对不丢稿；
// 4. Amend 勾选回填、取消完整还原原稿、仅改说明不改树以及已推送至上游提示但不硬拦截；
// 5. 可选 AI 草稿在无配置、生成失败与用户取消时保持低干扰降级，绝不阻挡常规手工输入与提交；
// 6. 真实 App.svelte 跨仓草稿隔离、F2b 冲突文件外部编辑器打开无回归、1280px/900px 窄窗与深浅主题切换完整验证。

import fs from 'node:fs';
import path from 'node:path';
import { afterEach, describe, expect, it, vi } from 'vitest';
import {
  DEFAULT_MAIN_LAYOUT,
  IPC_COMMANDS,
  MIN_MIDDLE_WIDTH,
  MIN_RIGHT_PANEL_WIDTH,
  MIN_WINDOW_WIDTH,
  resolveLayoutColumnWidths,
  setIpcTransportAdapter,
  type AppBootstrapResponse,
  type CommandError,
  type CommitRequest,
  type DiffBasis,
  type DiffRequest,
  type DiffResponse,
  type FileStatusEntry,
  type IpcTransportAdapter,
  type LayoutSnapshot,
  type OpenInEditorRequest,
  type OpenInEditorResult,
  type WindowKind,
} from '$lib/ipc';
import type {
  AmendBaselineResponse,
  BookmarkStoreSnapshot,
  RefTreeSnapshot,
  WindowFocusRequest,
  WindowFocusResponse,
} from '$lib/ipc_m11';
import { actionsStore } from '$stores/actions.svelte';
import { createDraftStore, draftStore } from '$stores/draft.svelte';
import { layoutStore } from '$stores/layout.svelte';
import { repoStore } from '$stores/repo.svelte';
import { createDiffViewerController } from '../../src/components/diff-viewer/diffViewerController';
import { clampComposerRatio } from '../../src/components/working-copy/workingCopySplitModel';
import {
  REPO_ROOT,
  compileClientSvelteComponent,
  createInMemorySvelteRenderer,
  flushMicrotasks,
  flushSync,
  makeSnapshot,
  mount,
  unmount,
  type TestElementNode,
} from './a-shared';

interface Deferred<T> {
  promise: Promise<T>;
  resolve: (value: T) => void;
  reject: (reason?: unknown) => void;
}

function createDeferred<T>(): Deferred<T> {
  let resolve!: (value: T) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

async function flushAsyncTicks(rounds = 12): Promise<void> {
  await flushMicrotasks(rounds);
  flushSync();
}

function sleepMs(ms: number): Promise<void> {
  return new Promise((resolve) => {
    setTimeout(resolve, ms);
  });
}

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

function makeFileEntry(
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

function makeDiffResponse(overrides: Partial<DiffResponse> = {}): DiffResponse {
  const repoPath = overrides.repoPath ?? 'src/dual.ts';
  const lines = overrides.lines ?? [
    {
      kind: 'Addition',
      hunkId: 'hunk-0',
      oldLineNumber: null,
      newLineNumber: 1,
      content: 'export const marker = "default";',
    },
  ];
  return {
    repoId: overrides.repoId ?? 'repo-ui5-diff',
    repoPath,
    displayPath: overrides.displayPath ?? repoPath,
    basis: overrides.basis ?? 'Unstaged',
    kind: overrides.kind ?? 'Text',
    stateVersion: overrides.stateVersion ?? 3,
    indexVersion: overrides.indexVersion ?? 2,
    requestId: overrides.requestId ?? 'req-diff-ui5',
    ignoreWhitespace: overrides.ignoreWhitespace ?? false,
    sourceFingerprint: overrides.sourceFingerprint ?? `fp-${repoPath}-${overrides.basis ?? 'Unstaged'}`,
    commitOid: null,
    parentOid: null,
    totalLines: overrides.totalLines ?? lines.length,
    totalBytes: overrides.totalBytes ?? 120,
    maxLineChars: overrides.maxLineChars ?? 64,
    summaryOnly: overrides.summaryOnly ?? false,
    truncatedReasons: overrides.truncatedReasons ?? [],
    oldMode: '100644',
    newMode: '100644',
    oldPath: repoPath,
    newPath: repoPath,
    hunkCount: lines.length > 0 ? 1 : 0,
    chunkIndex: 0,
    totalChunks: lines.length > 0 ? 1 : 0,
    offsetLines: 0,
    offsetBytes: 0,
    lines,
    chunks: [],
    contentText: null,
    imageDiff: null,
  };
}

/** 为测试 DOM 节点挂载原生 value setter 间谍，精确区分用户模拟输入与组件程序化覆写 */
function installDomValueWriteSpy(node: TestElementNode) {
  let current = node.value;
  let userWriting = false;
  const programmaticWrites: string[] = [];

  Object.defineProperty(node, 'value', {
    configurable: true,
    enumerable: true,
    get(): string {
      return current;
    },
    set(next: string) {
      current = next;
      if (!userWriting) {
        programmaticWrites.push(next);
      }
    },
  });

  return {
    /** 模拟真实用户敲击输入（不计入程序化覆写） */
    typeAsUser(host: ReturnType<typeof createInMemorySvelteRenderer>, nextValue: string): void {
      userWriting = true;
      try {
        node.value = nextValue;
      } finally {
        userWriting = false;
      }
      host.dispatchEvent(node, 'input');
    },
    getProgrammaticWrites(): readonly string[] {
      return programmaticWrites;
    },
  };
}

function makeMockBootstrap(): AppBootstrapResponse {
  return {
    appName: 'Turret',
    appVersion: '0.1.0-test',
    platform: 'macos',
    arch: 'aarch64',
    appDataDir: '/tmp/turret-ui5-app-data',
    defaultLayout: { ...DEFAULT_MAIN_LAYOUT },
    gitAvailable: true,
    gitVersion: 'git version 2.48.0',
    diffThresholds: {
      maxDiffLines: 10_000,
      maxDiffBytes: 2_000_000,
      maxDiffLineChars: 2_000,
      diffChunkMaxLines: 500,
      diffChunkMaxBytes: 262_144,
    },
  };
}

function makeEmptyBookmarks(): BookmarkStoreSnapshot {
  return { schemaVersion: 1, folders: [], bookmarks: [], recents: [] };
}

function makeSampleRefs(repoId: string, headOid: string): RefTreeSnapshot {
  return {
    repoId,
    stateVersion: 2,
    headRef: 'refs/heads/main',
    headOid,
    dirty: true,
    lastFetchTimestampMs: null,
    localBranches: [
      {
        fullName: 'refs/heads/main',
        shortName: 'main',
        kind: 'LocalBranch',
        targetOid: headOid,
        isHead: true,
        upstreamFullName: 'refs/remotes/origin/main',
        aheadBehind: { ahead: 0, behind: 0, diverged: false },
        remoteName: 'origin',
      },
    ],
    remoteBranches: [
      {
        fullName: 'refs/remotes/origin/main',
        shortName: 'origin/main',
        kind: 'RemoteBranch',
        targetOid: headOid,
        isHead: false,
        upstreamFullName: null,
        aheadBehind: null,
        remoteName: 'origin',
      },
    ],
    tags: [],
  };
}

async function openRepoThroughToolbar(
  host: ReturnType<typeof createInMemorySvelteRenderer>,
  root: TestElementNode,
  repoPath: string,
): Promise<void> {
  await sleepMs(95);
  const openBtn = host.findByTestId(root, 'toolbar-btn-open-repo');
  expect(openBtn).not.toBeNull();
  host.dispatchEvent(openBtn!, 'click');
  await flushAsyncTicks(6);

  const pathInput = host.findByTestId(root, 'toolbar-open-repo-input');
  const pathForm = host.findByTestId(root, 'toolbar-open-repo-prompt');
  expect(pathInput).not.toBeNull();
  expect(pathForm).not.toBeNull();

  pathInput!.value = repoPath;
  host.dispatchEvent(pathInput!, 'input');
  await sleepMs(95);
  host.dispatchEvent(pathForm!, 'submit');
  await flushAsyncTicks(16);
}

afterEach(() => {
  vi.restoreAllMocks();
  if (typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window) {
    Reflect.deleteProperty(window, '__TAURI_INTERNALS__');
  }
  if (typeof document !== 'undefined' && document.documentElement?.dataset) {
    delete document.documentElement.dataset.theme;
  }
  setIpcTransportAdapter(null);
  repoStore.reset();
  layoutStore.reset();
  draftStore.reset();
  actionsStore.setFocusState('working_copy', false);
});

describe('UI-5 · 工作区与提交端到端 UI 回归验收', () => {
  it('1. 树形/扁平视图切换、目录与文件三态半选、点击目录精准暂存/撤暂存与选区计数一致性', async () => {
    const files: FileStatusEntry[] = [
      makeFileEntry('src/core/ready.ts', { indexStatus: 'Added', worktreeStatus: 'Unmodified' }),
      makeFileEntry('src/core/partial.ts', { indexStatus: 'Modified', worktreeStatus: 'Modified' }),
      makeFileEntry('src/staged/only-a.ts', { indexStatus: 'Modified', worktreeStatus: 'Unmodified' }),
      makeFileEntry('src/staged/renamed.ts', {
        indexStatus: 'Renamed',
        worktreeStatus: 'Unmodified',
        oldPath: 'src/staged/before.ts',
      }),
      makeFileEntry('docs/todo.md', { indexStatus: 'Untracked', worktreeStatus: 'Untracked' }),
      makeFileEntry('docs/conflict.md', {
        indexStatus: 'Conflicted',
        worktreeStatus: 'Conflicted',
        isConflicted: true,
      }),
    ];

    const stageCalls: string[][] = [];
    const unstageCalls: string[][] = [];
    const editorOpened: string[] = [];
    let shouldFailNextStage = false;

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const root = host.createHostRoot();
    let mounted: Record<string, unknown> | null = null;

    try {
      const ClientFileList = await compileClientSvelteComponent<Record<string, unknown>>(
        'src/components/working-copy/FileList.svelte',
        host.renderer,
      );
      mounted = mount(ClientFileList, {
        target: root,
        renderer: host.renderer,
        props: {
          repoId: 'repo-ui5-files',
          files,
          allowedActions: {
            hasStagedChanges: true,
            canCommit: false,
            canStage: true,
            canUnstage: true,
            canContinueOperation: false,
            canSkipOperation: false,
            canAbortOperation: true,
            canCreateBranchAtHead: true,
          },
          onStagePaths: async (paths: string[]) => {
            stageCalls.push(paths);
            if (shouldFailNextStage) {
              const err: CommandError = {
                code: 'ExternalLock',
                message: '目录暂存遇到外部 index.lock 锁文件',
                retryable: true,
                details: null,
              };
              throw err;
            }
          },
          onUnstagePaths: async (paths: string[]) => {
            unstageCalls.push(paths);
          },
          onStageAll: async (paths: string[]) => {
            stageCalls.push(paths);
          },
          onUnstageAll: async (paths: string[]) => {
            unstageCalls.push(paths);
          },
          onOpenInEditor: async (repoPath: string) => {
            editorOpened.push(repoPath);
          },
        },
      });
      await flushAsyncTicks();

      // (1) 树形视图初始激活态 + 顶部选区计数与实际将提交集合 100% 一致
      const treeBtn = host.findByTestId(root, 'file-list-mode-tree')!;
      const flatBtn = host.findByTestId(root, 'file-list-mode-flat')!;
      expect(treeBtn.getAttribute('aria-pressed')).toBe('true');
      expect(flatBtn.getAttribute('aria-pressed')).toBe('false');
      expect(host.findAllByTestId(root, 'file-list-dir-row').length).toBeGreaterThanOrEqual(4);

      // 将提交 = ready(全) + partial(半) + only-a(全) + renamed(全) = 4；部分暂存 = 1；未暂存 = partial + todo = 2；冲突 = 1
      const summaryStaged = host.findByTestId(root, 'file-list-summary-staged')!;
      const summaryPartial = host.findByTestId(root, 'file-list-summary-partial')!;
      const summaryUnstaged = host.findByTestId(root, 'file-list-summary-unstaged')!;
      const summaryConflict = host.findByTestId(root, 'file-list-summary-conflict')!;
      expect(host.getTextContent(summaryStaged)).toContain('将提交 4');
      expect(host.getTextContent(summaryPartial)).toContain('部分暂存 1');
      expect(host.getTextContent(summaryUnstaged)).toContain('未暂存 2');
      expect(host.getTextContent(summaryConflict)).toContain('冲突 1');

      // (2) 目录节点三态与半选（indeterminate / aria-checked="mixed"）严格映射真实状态
      const dirCheckboxes = host.findAllByTestId(root, 'file-list-dir-checkbox');
      const findDirBox = (dirPath: string) =>
        dirCheckboxes.find((box) => box.getAttribute('data-dir-path') === dirPath) ?? null;

      const srcCoreBox = findDirBox('src/core')!;
      const srcStagedBox = findDirBox('src/staged')!;
      const docsBox = findDirBox('docs')!;
      expect(srcCoreBox.getAttribute('aria-checked')).toBe('mixed');
      expect(srcCoreBox.getAttribute('data-checkbox-state')).toBe('indeterminate');
      expect(srcCoreBox.getAttribute('data-indeterminate')).toBe('true');

      expect(srcStagedBox.getAttribute('aria-checked')).toBe('true');
      expect(srcStagedBox.getAttribute('data-checkbox-state')).toBe('checked');

      expect(docsBox.getAttribute('aria-checked')).toBe('false');
      expect(docsBox.getAttribute('data-checkbox-state')).toBe('unchecked');
      // 含冲突目录复选框在 aria-label 与 title 中显式提醒冲突数量与标记已解决语义（P2-4）
      expect(docsBox.getAttribute('aria-label')).toContain('含 1 个冲突文件');
      expect(docsBox.getAttribute('aria-label')).toContain('暂存将标记冲突已解决');
      expect(docsBox.getAttribute('title')).toContain('含 1 个冲突文件');

      // 点击半选目录 src/core 复选框 -> 仅暂存其下剩余可暂存文件 src/core/partial.ts，且绝不意外折叠该目录
      host.dispatchEvent(srcCoreBox, 'click');
      await flushAsyncTicks();
      expect(stageCalls).toEqual([['src/core/partial.ts']]);
      const srcCoreRowAfter = host
        .findAllByTestId(root, 'file-list-dir-row')
        .find((row) => row.getAttribute('data-dir-path') === 'src/core')!;
      expect(srcCoreRowAfter.getAttribute('aria-expanded')).toBe('true');

      // 键盘可达验证（P2-3）：聚焦目录行按 Space 触发目录级三态暂存/取消暂存，且 ArrowLeft/ArrowRight/Enter 仍正常折叠展开
      const srcStagedRow = host
        .findAllByTestId(root, 'file-list-dir-row')
        .find((row) => row.getAttribute('data-dir-path') === 'src/staged')!;
      host.dispatchEvent(srcCoreRowAfter, 'focus');
      host.dispatchEvent(srcCoreRowAfter, 'keydown', { key: ' ', code: 'Space' });
      await flushAsyncTicks();
      expect(stageCalls).toEqual([['src/core/partial.ts'], ['src/core/partial.ts']]);
      expect(srcCoreRowAfter.getAttribute('aria-expanded')).toBe('true');

      host.dispatchEvent(srcStagedRow, 'focus');
      host.dispatchEvent(srcStagedRow, 'keydown', { key: ' ', code: 'Space' });
      await flushAsyncTicks();
      expect(unstageCalls).toEqual([
        ['src/staged/only-a.ts', 'src/staged/before.ts', 'src/staged/renamed.ts'],
      ]);

      host.dispatchEvent(srcCoreRowAfter, 'keydown', { key: 'ArrowLeft' });
      flushSync();
      expect(srcCoreRowAfter.getAttribute('aria-expanded')).toBe('false');
      host.dispatchEvent(srcCoreRowAfter, 'keydown', { key: 'ArrowRight' });
      flushSync();
      expect(srcCoreRowAfter.getAttribute('aria-expanded')).toBe('true');
      host.dispatchEvent(srcCoreRowAfter, 'keydown', { key: 'Enter' });
      flushSync();
      expect(srcCoreRowAfter.getAttribute('aria-expanded')).toBe('false');
      host.dispatchEvent(srcCoreRowAfter, 'keydown', { key: 'Enter' });
      flushSync();
      expect(srcCoreRowAfter.getAttribute('aria-expanded')).toBe('true');

      // 点击全选目录 src/staged 复选框 -> 准确取消暂存目录下全部文件（含 Renamed 的 oldPath + repoPath）
      host.dispatchEvent(srcStagedBox, 'click');
      await flushAsyncTicks();
      expect(unstageCalls).toEqual([
        ['src/staged/only-a.ts', 'src/staged/before.ts', 'src/staged/renamed.ts'],
        ['src/staged/only-a.ts', 'src/staged/before.ts', 'src/staged/renamed.ts'],
      ]);

      // 目录暂存失败 -> 展示中文错误且绝不伪造勾选态
      shouldFailNextStage = true;
      host.dispatchEvent(docsBox, 'click');
      await flushAsyncTicks();
      expect(host.getTextContent(host.findByTestId(root, 'file-list-error-message')!)).toContain(
        'index.lock',
      );
      expect(docsBox.getAttribute('aria-checked')).toBe('false');

      // (3) 切换扁平视图：无目录行，激活态准确反转，且冲突文件外部编辑器按钮仍可点击打开
      host.dispatchEvent(flatBtn, 'click');
      flushSync();
      expect(treeBtn.getAttribute('aria-pressed')).toBe('false');
      expect(flatBtn.getAttribute('aria-pressed')).toBe('true');
      expect(host.findAllByTestId(root, 'file-list-dir-row')).toHaveLength(0);
      expect(host.findAllByTestId(root, 'file-list-file-row')).toHaveLength(6);

      const conflictEditorBtn = host.findByTestId(root, 'file-list-open-editor')!;
      expect(conflictEditorBtn.getAttribute('data-editor-path')).toBe('docs/conflict.md');
      host.dispatchEvent(conflictEditorBtn, 'click');
      await flushAsyncTicks();
      expect(editorOpened).toEqual(['docs/conflict.md']);
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  it('2. 双基准 Diff 预览（已暂存 vs 未暂存）、半选双侧徽章、快切防旧请求抢占与空态一键切换', async () => {
    const deferredByReq = new Map<string, Deferred<DiffResponse>>();
    const capturedRequests: DiffRequest[] = [];

    const controller = createDiffViewerController({
      initialBasis: 'Unstaged',
      fetcher: (req) => {
        capturedRequests.push(req);
        const key = `${req.basis}#${capturedRequests.length}`;
        const deferred = createDeferred<DiffResponse>();
        deferredByReq.set(key, deferred);
        return deferred.promise;
      },
    });

    const partialFile = makeFileEntry('src/dual.ts', {
      indexStatus: 'Modified',
      worktreeStatus: 'Modified',
    });

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const root = host.createHostRoot();
    let mounted: Record<string, unknown> | null = null;

    try {
      const ClientDiffViewer = await compileClientSvelteComponent<Record<string, unknown>>(
        'src/components/diff-viewer/DiffViewer.svelte',
        host.renderer,
      );
      mounted = mount(ClientDiffViewer, {
        target: root,
        renderer: host.renderer,
        props: {
          controller,
          target: {
            repoId: 'repo-ui5-diff',
            repoPath: 'src/dual.ts',
            displayPath: 'src/dual.ts',
            stateVersion: 3,
            indexVersion: 2,
          },
          fileStatus: partialFile,
        },
      });
      await flushAsyncTicks();

      // (1) 初始 Unstaged 基准：清晰标识 Worktree vs Index · 仅在工作区 + 双侧变更徽章
      const contextBar = host.findByTestId(root, 'diff-basis-context-bar')!;
      expect(contextBar.getAttribute('data-active-basis')).toBe('Unstaged');
      expect(contextBar.getAttribute('data-partial-staged')).toBe('true');
      expect(host.getTextContent(host.findByTestId(root, 'diff-basis-context-label')!)).toContain(
        'Worktree vs Index',
      );
      expect(host.getTextContent(host.findByTestId(root, 'diff-basis-context-scope')!)).toContain(
        '仅在工作区',
      );
      expect(host.findByTestId(root, 'diff-dual-basis-badge')).not.toBeNull();

      // 响应第 1 个 Unstaged 请求
      const req1 = capturedRequests[0]!;
      deferredByReq.get('Unstaged#1')!.resolve(
        makeDiffResponse({
          basis: 'Unstaged',
          requestId: req1.requestId,
          lines: [
            {
              kind: 'Addition',
              hunkId: 'hunk-0',
              oldLineNumber: null,
              newLineNumber: 10,
              content: 'const unstagedWorktreeChange = true;',
            },
          ],
        }),
      );
      await flushAsyncTicks();
      expect(host.getTextContent(root)).toContain('unstagedWorktreeChange');

      // (2) 快速切换 Unstaged -> Staged -> Unstaged：后发的 Unstaged 先回，迟到的 Staged 绝不抢占
      host.dispatchEvent(host.findByTestId(root, 'diff-basis-staged')!, 'click');
      await flushAsyncTicks(4);
      expect(host.findByTestId(root, 'diff-basis-context-bar')!.getAttribute('data-active-basis')).toBe(
        'Staged',
      );
      expect(host.getTextContent(host.findByTestId(root, 'diff-basis-context-label')!)).toContain(
        'Index vs HEAD',
      );
      expect(host.getTextContent(host.findByTestId(root, 'diff-basis-context-scope')!)).toContain(
        '将纳入本次提交',
      );

      host.dispatchEvent(host.findByTestId(root, 'diff-basis-unstaged')!, 'click');
      await flushAsyncTicks(4);
      expect(capturedRequests).toHaveLength(3);

      const req3 = capturedRequests[2]!;
      deferredByReq.get('Unstaged#3')!.resolve(
        makeDiffResponse({
          basis: 'Unstaged',
          requestId: req3.requestId,
          lines: [
            {
              kind: 'Addition',
              hunkId: 'hunk-0',
              oldLineNumber: null,
              newLineNumber: 12,
              content: 'const latestUnstagedWins = true;',
            },
          ],
        }),
      );
      await flushAsyncTicks();
      expect(host.getTextContent(root)).toContain('latestUnstagedWins');

      // 迟到的第 2 次 Staged 响应到达 -> 必须被丢弃，画面保持最新 Unstaged
      const req2 = capturedRequests[1]!;
      deferredByReq.get('Staged#2')!.resolve(
        makeDiffResponse({
          basis: 'Staged',
          requestId: req2.requestId,
          lines: [
            {
              kind: 'Addition',
              hunkId: 'hunk-0',
              oldLineNumber: null,
              newLineNumber: 5,
              content: 'const staleStagedShouldBeDropped = true;',
            },
          ],
        }),
      );
      await flushAsyncTicks();
      expect(host.getTextContent(root)).toContain('latestUnstagedWins');
      expect(host.getTextContent(root)).not.toContain('staleStagedShouldBeDropped');
      expect(controller.getState().droppedStaleCount).toBeGreaterThanOrEqual(1);

      // (3) 仅未暂存文件切至 Staged 呈现空 Diff：精准空态说明 + 一键切换回 Unstaged
      await unmount(mounted);
      mounted = null;

      const emptyBasisRequests: DiffBasis[] = [];
      const singleSideController = createDiffViewerController({
        initialBasis: 'Staged',
        fetcher: async (req) => {
          emptyBasisRequests.push(req.basis);
          if (req.basis === 'Staged') {
            return makeDiffResponse({
              repoPath: 'src/work-only.ts',
              basis: 'Staged',
              requestId: req.requestId,
              lines: [],
              totalLines: 0,
              hunkCount: 0,
            });
          }
          return makeDiffResponse({
            repoPath: 'src/work-only.ts',
            basis: 'Unstaged',
            requestId: req.requestId,
            lines: [
              {
                kind: 'Addition',
                hunkId: 'hunk-0',
                oldLineNumber: null,
                newLineNumber: 1,
                content: 'const switchedToUnstagedContent = 1;',
              },
            ],
          });
        },
      });

      mounted = mount(ClientDiffViewer, {
        target: root,
        renderer: host.renderer,
        props: {
          controller: singleSideController,
          target: {
            repoId: 'repo-ui5-diff',
            repoPath: 'src/work-only.ts',
            displayPath: 'src/work-only.ts',
            stateVersion: 3,
            indexVersion: 2,
          },
          fileStatus: makeFileEntry('src/work-only.ts', {
            indexStatus: 'Unmodified',
            worktreeStatus: 'Modified',
          }),
        },
      });
      await flushAsyncTicks();

      const emptyBox = host.findByTestId(root, 'unified-diff-empty')!;
      expect(host.getTextContent(emptyBox)).toContain('Index vs HEAD');
      const quickSwitchBtn = host.findByTestId(root, 'diff-empty-switch-basis-btn')!;
      expect(quickSwitchBtn.getAttribute('data-target-basis')).toBe('Unstaged');

      host.dispatchEvent(quickSwitchBtn, 'click');
      await flushAsyncTicks();
      expect(emptyBasisRequests).toEqual(['Staged', 'Unstaged']);
      expect(host.getTextContent(root)).toContain('switchedToUnstagedContent');
      singleSideController.dispose();

      // (4) 冲突文件空文本 Diff（P2-4）：优先展示冲突解决中文指引，绝不误报“内容一致”或给无效切换按钮
      await unmount(mounted);
      mounted = null;

      const conflictController = createDiffViewerController({
        initialBasis: 'Staged',
        fetcher: async (req) =>
          makeDiffResponse({
            repoPath: 'src/conflict.ts',
            basis: req.basis,
            requestId: req.requestId,
            lines: [],
            totalLines: 0,
            hunkCount: 0,
          }),
      });
      mounted = mount(ClientDiffViewer, {
        target: root,
        renderer: host.renderer,
        props: {
          controller: conflictController,
          target: {
            repoId: 'repo-ui5-diff',
            repoPath: 'src/conflict.ts',
            displayPath: 'src/conflict.ts',
            stateVersion: 3,
            indexVersion: 2,
          },
          fileStatus: makeFileEntry('src/conflict.ts', {
            indexStatus: 'Conflicted',
            worktreeStatus: 'Conflicted',
            isConflicted: true,
          }),
        },
      });
      await flushAsyncTicks();
      const conflictEmpty = host.findByTestId(root, 'unified-diff-empty')!;
      expect(host.getTextContent(conflictEmpty)).toContain('未解决冲突');
      expect(host.getTextContent(conflictEmpty)).toContain('外部编辑器');
      expect(host.getTextContent(conflictEmpty)).not.toContain('内容一致');
      expect(host.findByTestId(root, 'diff-empty-switch-basis-btn')).toBeNull();
      conflictController.dispose();
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      controller.dispose();
      restoreGlobals();
    }
  });

  it('3. 提交表单原生撤销栈保护、Body 折叠/展开、Hooks 阶段反馈（pre-commit 改 Index & commit-msg）与失败不丢稿', async () => {
    const repoId = 'repo-ui5-composer';
    const store = createDraftStore({ repoId, indexVersion: 2, headOid: makeOid(501) });
    let snap = makeSnapshot({
      repoId,
      stateVersion: 4,
      indexVersion: 2,
      headOid: makeOid(501),
      files: [
        makeFileEntry('src/a.ts', { indexStatus: 'Modified', worktreeStatus: 'Unmodified' }),
        makeFileEntry('src/b.ts', { indexStatus: 'Modified', worktreeStatus: 'Modified' }),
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

    let commitAttempt = 0;

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const root = host.createHostRoot();
    let mounted: Record<string, unknown> | null = null;

    try {
      const ClientComposer = await compileClientSvelteComponent<Record<string, unknown>>(
        'src/components/working-copy/Composer.svelte',
        host.renderer,
      );
      mounted = mount(ClientComposer, {
        target: root,
        renderer: host.renderer,
        props: {
          store,
          snapshot: snap,
          commitExecutor: async () => {
            commitAttempt += 1;
            if (commitAttempt === 1) {
              // 正例：pre-commit 修改暂存区后失败（stateVersion 4 -> 5 且 indexVersion 2 -> 3）
              const preCommitErr: CommandError = {
                code: 'HookFailed',
                message: 'Git pre-commit hook failed: prettier formatted src/a.ts and rejected commit',
                retryable: true,
                details: {
                  hookStage: 'pre-commit',
                  stderr: 'pre-commit: prettier formatted src/a.ts and rejected commit',
                },
                latestStateVersion: 5,
                latestIndexVersion: 3,
              };
              throw preCommitErr;
            }
            if (commitAttempt === 2) {
              // 反例 1 + 3：多 Hook 串联（pre-commit 通过输出日志，随后 commit-msg 拒绝），真实后端写后重扫推进 stateVersion 5 -> 6 但 indexVersion 保持 3
              const commitMsgErr: CommandError = {
                code: 'HookFailed',
                message: 'Git commit-msg hook failed: [pre-commit] lint passed\nmissing ticket prefix',
                retryable: true,
                details: {
                  stderr: '[pre-commit] lint passed\n.git/hooks/commit-msg: missing ticket prefix',
                },
                latestStateVersion: 6,
                latestIndexVersion: 3,
              };
              throw commitMsgErr;
            }
            // 反例 4：pre-commit 已通过并输出日志，但后续因 GPG 签名失败报 GitCliFailed（非 Hook 错误）
            const gpgFailErr: CommandError = {
              code: 'GitCliFailed',
              message: 'git commit failed: error: gpg failed to sign the data',
              retryable: false,
              details: {
                stderr: '[pre-commit] lint passed\nerror: gpg failed to sign the data',
              },
              latestStateVersion: 7,
              latestIndexVersion: 3,
            };
            throw gpgFailErr;
          },
          refreshSnapshot: async () => {
            if (commitAttempt === 1) {
              snap = makeSnapshot({
                ...snap,
                stateVersion: 5,
                indexVersion: 3,
              });
            } else if (commitAttempt === 2) {
              snap = makeSnapshot({
                ...snap,
                stateVersion: 6,
                indexVersion: 3,
              });
            } else {
              snap = makeSnapshot({
                ...snap,
                stateVersion: 7,
                indexVersion: 3,
              });
            }
            return snap;
          },
        },
      });
      await flushAsyncTicks();

      // (1) 空标题时清晰呈现页面内不可提交原因
      const disabledReasonEl = host.findByTestId(root, 'composer-submit-disabled-reason')!;
      expect(host.getTextContent(disabledReasonEl)).toContain('提交标题');
      expect(host.findByTestId(root, 'composer-commit-button')!.getAttribute('aria-disabled')).toBe(
        'true',
      );

      // (2) 安装原生 value setter 间谍，验证用户输入期间 0 次程序化覆写 DOM value（保护原生 Cmd+Z / Ctrl+Z 撤销栈）
      const subjectEl = host.findByTestId(root, 'composer-subject-input')!;
      const bodyEl = host.findByTestId(root, 'composer-body-input')!;
      const subjectSpy = installDomValueWriteSpy(subjectEl);
      const bodySpy = installDomValueWriteSpy(bodyEl);

      const typedSubject =
        'feat(ui5): 保护原生撤销栈与完整提交表单草稿内容_exceeding_fifty_chars_soft_limit';
      const typedBody =
        '第一段详细说明\n这是一行故意超过七十二个字符限制的正文内容用来验证软提示绝不截断用户原文_1234567890abcdefghijklmnopqrstuvwxyz_extra_padding';

      subjectSpy.typeAsUser(host, typedSubject);
      bodySpy.typeAsUser(host, typedBody);
      flushSync();

      // 用户输入后：0 次程序化覆写 DOM value、超长仅软提示不截断、可提交范围摘要出现
      expect(subjectSpy.getProgrammaticWrites()).toEqual([]);
      expect(bodySpy.getProgrammaticWrites()).toEqual([]);
      expect(host.findByTestId(root, 'composer-subject-counter')!.getAttribute('data-over-limit')).toBe(
        'true',
      );
      expect(host.findByTestId(root, 'composer-body-counter')!.getAttribute('data-over-limit')).toBe(
        'true',
      );
      expect(host.getTextContent(host.findByTestId(root, 'composer-commit-scope-summary')!)).toContain(
        '2 个已暂存文件',
      );

      // (3) Body 可收起/展开且不丢失任何内容，收起态与展开态均无悬空 ARIA ID（P2-2）
      const bodyToggleBtn = host.findByTestId(root, 'composer-body-toggle-btn')!;
      expect(bodyToggleBtn.getAttribute('aria-expanded')).toBe('true');
      expect(bodyToggleBtn.getAttribute('aria-controls')).toBe('composer-body-field');
      host.dispatchEvent(bodyToggleBtn, 'click');
      flushSync();
      expect(bodyToggleBtn.getAttribute('aria-expanded')).toBe('false');
      expect(bodyToggleBtn.getAttribute('aria-controls')).toBe('composer-body-collapsed');
      expect(host.findByTestId(root, 'composer-body-input')).toBeNull();
      const collapsedSummaryBtn = host.findByTestId(root, 'composer-body-collapsed-summary')!;
      expect(collapsedSummaryBtn.getAttribute('id')).toBe('composer-body-collapsed');
      expect(host.getTextContent(collapsedSummaryBtn)).toContain('2 行');

      host.dispatchEvent(bodyToggleBtn, 'click');
      flushSync();
      expect(bodyToggleBtn.getAttribute('aria-expanded')).toBe('true');
      expect(bodyToggleBtn.getAttribute('aria-controls')).toBe('composer-body-field');
      expect(host.findByTestId(root, 'composer-body-input')!.value).toBe(typedBody);

      // (4) 提交触发 pre-commit Hook 修改 Index 后拒绝 -> 刷新快照、呈现 Hook 阶段与 Index 变更徽章、草稿 100% 保留、DOM 0 覆写
      const formEl = root.querySelector('form')!;
      host.dispatchEvent(formEl, 'submit');
      await flushAsyncTicks(14);

      expect(host.findByTestId(root, 'composer-error-panel')).not.toBeNull();
      expect(host.findByTestId(root, 'composer-hook-stage-badge')!.getAttribute('data-hook-stage')).toBe(
        'pre-commit',
      );
      expect(host.findByTestId(root, 'composer-hook-index-changed-badge')).not.toBeNull();
      expect(host.findByTestId(root, 'composer-refresh-review-banner')).not.toBeNull();
      expect(host.getTextContent(host.findByTestId(root, 'composer-error-stderr')!)).toContain(
        'prettier formatted',
      );
      expect(host.findByTestId(root, 'composer-draft-preserved-notice')).not.toBeNull();
      expect(store.subject).toBe(typedSubject);
      expect(store.body).toBe(typedBody);
      expect(subjectSpy.getProgrammaticWrites()).toEqual([]);

      // (5) 点击“确认最新暂存并允许重试”清除 requiresRefreshReview 后，错误卡片仍在且 pre-commit 的“Hook 已修改暂存区/状态”徽章保持准确不凭空消失
      host.dispatchEvent(host.findByTestId(root, 'composer-confirm-refresh-button')!, 'click');
      flushSync();
      expect(host.findByTestId(root, 'composer-refresh-review-banner')).toBeNull();
      expect(host.findByTestId(root, 'composer-error-panel')).not.toBeNull();
      expect(host.findByTestId(root, 'composer-hook-index-changed-badge')).not.toBeNull();

      // (6) 重试触发多 Hook 串联：pre-commit 通过输出日志，commit-msg 拒绝（stateVersion 5->6 但 indexVersion 保持 3）
      // -> 阶段准确识别为 commit-msg，不被 pre-commit 覆盖，且绝不误报“Hook 已修改暂存区/状态”徽章
      host.dispatchEvent(formEl, 'submit');
      await flushAsyncTicks(14);

      expect(host.findByTestId(root, 'composer-refresh-review-banner')).not.toBeNull();
      expect(host.findByTestId(root, 'composer-hook-stage-badge')!.getAttribute('data-hook-stage')).toBe(
        'commit-msg',
      );
      expect(host.findByTestId(root, 'composer-hook-index-changed-badge')).toBeNull();
      expect(store.subject).toBe(typedSubject);
      expect(store.body).toBe(typedBody);
      expect(subjectSpy.getProgrammaticWrites()).toEqual([]);

      // (7) 确认快照后再次重试：pre-commit 输出日志但随后 GPG 签名失败（GitCliFailed）-> 绝不渲染 Hook 阶段徽章与修改暂存区徽章
      host.dispatchEvent(host.findByTestId(root, 'composer-confirm-refresh-button')!, 'click');
      flushSync();
      host.dispatchEvent(formEl, 'submit');
      await flushAsyncTicks(14);

      expect(host.findByTestId(root, 'composer-error-panel')!.getAttribute('data-error-code')).toBe(
        'GitCliFailed',
      );
      expect(host.findByTestId(root, 'composer-hook-stage-badge')).toBeNull();
      expect(host.findByTestId(root, 'composer-hook-index-changed-badge')).toBeNull();
      expect(store.subject).toBe(typedSubject);
      expect(store.body).toBe(typedBody);
      expect(subjectSpy.getProgrammaticWrites()).toEqual([]);
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      store.dispose();
      restoreGlobals();
    }
  });

  it('4. Amend 回填与取消还原、已推送提示不硬拦截、仅改说明不改树，以及可选 AI 降级绝不阻挡常规手工提交', async () => {
    const repoId = 'repo-ui5-amend-ai';
    const headOid = makeOid(520);
    const store = createDraftStore({ repoId, indexVersion: 1, headOid });

    const cleanTreeSnap = makeSnapshot({
      repoId,
      stateVersion: 2,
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

    const pushedBaseline: AmendBaselineResponse = {
      repoId,
      stateVersion: 2,
      indexVersion: 1,
      headOid,
      parentOids: [makeOid(519)],
      subject: 'feat(core): previous pushed commit subject',
      body: 'previous pushed commit body line',
      isRootCommit: false,
      isMergeCommit: false,
      isPushedToUpstream: true,
      upstreamRef: 'refs/remotes/origin/main',
      canAmendMessageOnly: true,
    };

    const capturedCommits: CommitRequest[] = [];
    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    let mountedComposer: Record<string, unknown> | null = null;
    let mountedAi: Record<string, unknown> | null = null;

    try {
      const ClientAiControls = await compileClientSvelteComponent<Record<string, unknown>>(
        'src/components/working-copy/AiControls.svelte',
        host.renderer,
      );
      const ClientComposer = await compileClientSvelteComponent<Record<string, unknown>>(
        'src/components/working-copy/Composer.svelte',
        host.renderer,
      );

      const aiContainer = host.createHostRoot();
      const composerContainer = host.createHostRoot();

      // (1) 无 AI 配置时 AI 控件保持低干扰降级态，绝不阻挡常规提交与 Amend
      mountedAi = mount(ClientAiControls, {
        target: aiContainer,
        renderer: host.renderer,
        props: {
          store,
          actions: null,
          snapshot: cleanTreeSnap,
          aiConfigured: false,
        },
      });
      mountedComposer = mount(ClientComposer, {
        target: composerContainer,
        renderer: host.renderer,
        props: {
          store,
          snapshot: cleanTreeSnap,
          amendBaselineLoader: async () => pushedBaseline,
          commitExecutor: async (req: CommitRequest) => {
            capturedCommits.push(req);
            return makeSnapshot({
              ...cleanTreeSnap,
              stateVersion: 3,
              headOid: makeOid(521),
            });
          },
        },
      });
      await flushAsyncTicks();

      const aiRoot = host.findByTestId(aiContainer, 'ai-controls-root')!;
      expect(aiRoot.getAttribute('data-ai-degraded')).toBe('true');
      expect(host.findByTestId(aiContainer, 'ai-controls-optional-badge')).not.toBeNull();
      expect(host.findByTestId(aiContainer, 'ai-controls-generate-button')!.getAttribute('aria-disabled')).toBe(
        'true',
      );

      // (2) 先手写草稿 -> 勾选 Amend -> 回填上次提交说明 + 展示已推送提示但不阻断提交 + 仅改说明模式
      const subjectEl = host.findByTestId(composerContainer, 'composer-subject-input')!;
      const bodyEl = host.findByTestId(composerContainer, 'composer-body-input')!;
      subjectEl.value = 'hand-written normal draft';
      host.dispatchEvent(subjectEl, 'input');
      bodyEl.value = 'hand-written body draft';
      host.dispatchEvent(bodyEl, 'input');
      flushSync();

      const amendCheckbox = host.findByTestId(composerContainer, 'composer-amend-checkbox')!;
      amendCheckbox.checked = true;
      host.dispatchEvent(amendCheckbox, 'change');
      await flushAsyncTicks(12);

      expect(subjectEl.value).toBe('feat(core): previous pushed commit subject');
      expect(bodyEl.value).toBe('previous pushed commit body line');
      expect(host.findByTestId(composerContainer, 'composer-amend-pushed-warning')).not.toBeNull();
      expect(host.findByTestId(composerContainer, 'composer-amend-message-only-note')).not.toBeNull();
      const commitBtn = host.findByTestId(composerContainer, 'composer-commit-button')!;
      expect(host.getTextContent(commitBtn)).toContain('Amend（仅改说明）');
      // 已推送提示不硬拦截提交按钮
      expect(commitBtn.getAttribute('aria-disabled')).toBeNull();

      // (3) 取消勾选 Amend -> 100% 完整还原先前手写草稿
      amendCheckbox.checked = false;
      host.dispatchEvent(amendCheckbox, 'change');
      await flushAsyncTicks(8);
      expect(subjectEl.value).toBe('hand-written normal draft');
      expect(bodyEl.value).toBe('hand-written body draft');
      expect(host.findByTestId(composerContainer, 'composer-amend-pushed-warning')).toBeNull();

      // (4) 再次勾选 Amend 并直接提交仅改说明（无 AI 配置照常成功提交）
      amendCheckbox.checked = true;
      host.dispatchEvent(amendCheckbox, 'change');
      await flushAsyncTicks(12);
      subjectEl.value = 'feat(core): amended message without AI';
      host.dispatchEvent(subjectEl, 'input');
      flushSync();

      const formEl = composerContainer.querySelector('form')!;
      host.dispatchEvent(formEl, 'submit');
      await flushAsyncTicks(12);

      expect(capturedCommits).toHaveLength(1);
      expect(capturedCommits[0]).toMatchObject({
        repoId,
        subject: 'feat(core): amended message without AI',
        body: 'previous pushed commit body line',
        amend: true,
      });

      // (5) AI 生成失败与用户取消后均完整保留原草稿，仍可顺畅手工输入与提交
      store.setSubject('draft before ai error');
      const failIdentity = store.issueAiStreamIdentity({
        repoId,
        indexVersion: 1,
        baseOid: makeOid(521),
        commitMode: 'normal',
      });
      expect(failIdentity).not.toBeNull();
      store.beginAiStream(failIdentity!);
      store.applyStreamFrame({
        kind: 'failed',
        requestId: failIdentity!.requestId,
        operationId: failIdentity!.operationId,
        seq: 1,
        error: {
          code: 'Internal',
          message: '上游 AI 服务暂时超时',
          retryable: true,
          details: null,
        },
      });
      flushSync();
      expect(store.subject).toBe('draft before ai error');
      expect(host.findByTestId(aiContainer, 'ai-controls-error')).not.toBeNull();

      // 用户取消进行中的 AI 生成后同样保留原草稿，绝不干扰手工输入
      const cancelIdentity = store.issueAiStreamIdentity({
        repoId,
        indexVersion: 1,
        baseOid: makeOid(521),
        commitMode: 'normal',
      });
      expect(cancelIdentity).not.toBeNull();
      store.beginAiStream(cancelIdentity!);
      store.cancelAiStream('user_cancel');
      flushSync();
      expect(store.subject).toBe('draft before ai error');
      expect(host.findByTestId(aiContainer, 'ai-controls-cancelled-note')).not.toBeNull();

      // (6) P2-2：defaultBodyExpanded={false} 下初始收起，当 Amend 回填或 AI 采纳非空正文时自动展开，用户手动收起后保持稳定
      await unmount(mountedComposer);
      mountedComposer = null;
      const collapsedStore = createDraftStore({ repoId, indexVersion: 1, headOid });
      const collapsedContainer = host.createHostRoot();
      mountedComposer = mount(ClientComposer, {
        target: collapsedContainer,
        renderer: host.renderer,
        props: {
          store: collapsedStore,
          snapshot: cleanTreeSnap,
          defaultBodyExpanded: false,
          amendBaselineLoader: async () => pushedBaseline,
        },
      });
      await flushAsyncTicks();

      const collapsedToggle = host.findByTestId(collapsedContainer, 'composer-body-toggle-btn')!;
      expect(collapsedToggle.getAttribute('aria-expanded')).toBe('false');
      expect(collapsedToggle.getAttribute('aria-controls')).toBe('composer-body-collapsed');
      expect(host.findByTestId(collapsedContainer, 'composer-body-input')).toBeNull();

      // 勾选 Amend 回填非空正文 -> 自动展开正文区
      const collapsedAmendCheckbox = host.findByTestId(
        collapsedContainer,
        'composer-amend-checkbox',
      )!;
      collapsedAmendCheckbox.checked = true;
      host.dispatchEvent(collapsedAmendCheckbox, 'change');
      await flushAsyncTicks(12);

      expect(collapsedToggle.getAttribute('aria-expanded')).toBe('true');
      expect(collapsedToggle.getAttribute('aria-controls')).toBe('composer-body-field');
      expect(host.findByTestId(collapsedContainer, 'composer-body-input')!.value).toBe(
        'previous pushed commit body line',
      );

      // 用户主动点击收起后，保持收起态不被打回
      host.dispatchEvent(collapsedToggle, 'click');
      flushSync();
      expect(collapsedToggle.getAttribute('aria-expanded')).toBe('false');
      expect(host.findByTestId(collapsedContainer, 'composer-body-input')).toBeNull();

      // 取消 Amend 后通过 AI 预览采纳新非空正文 -> 再次自动展开正文区
      collapsedAmendCheckbox.checked = false;
      host.dispatchEvent(collapsedAmendCheckbox, 'change');
      await flushAsyncTicks(8);
      const adoptIdentity = collapsedStore.issueAiStreamIdentity({
        repoId,
        indexVersion: 1,
        baseOid: headOid,
        commitMode: 'normal',
      });
      expect(adoptIdentity).not.toBeNull();
      collapsedStore.beginAiStream(adoptIdentity!);
      collapsedStore.applyStreamFrame({
        kind: 'delta',
        requestId: adoptIdentity!.requestId,
        operationId: adoptIdentity!.operationId,
        seq: 1,
        chunk: 'feat(ui5): ai adopted subject\n\nAI generated body detail',
      });
      collapsedStore.applyStreamFrame({
        kind: 'completed',
        requestId: adoptIdentity!.requestId,
        operationId: adoptIdentity!.operationId,
        seq: 2,
        stateVersion: 2,
      });
      collapsedStore.adoptAiPreview();
      flushSync();
      expect(collapsedToggle.getAttribute('aria-expanded')).toBe('true');
      expect(host.findByTestId(collapsedContainer, 'composer-body-input')!.value).toBe(
        'AI generated body detail',
      );
      collapsedStore.dispose();
    } finally {
      if (mountedComposer !== null) {
        await unmount(mountedComposer);
      }
      if (mountedAi !== null) {
        await unmount(mountedAi);
      }
      store.dispose();
      restoreGlobals();
    }
  });

  it('5. 真实 App.svelte 跨仓草稿隔离、F2b 冲突文件打开无回归、900px 窄窗与深浅主题对称切换', async () => {
    const repoA = 'repo-ui5-app-a';
    const repoB = 'repo-ui5-app-b';
    const headA = makeOid(551);
    const headB = makeOid(552);

    const snapA = makeSnapshot({
      repoId: repoA,
      worktreePath: `/tmp/${repoA}`,
      gitDirPath: `/tmp/${repoA}/.git`,
      stateVersion: 2,
      indexVersion: 1,
      headOid: headA,
      operationKind: 'Merging',
      conflictCount: 1,
      conflictedPaths: ['src/conflict-a.ts'],
      files: [
        makeFileEntry('src/conflict-a.ts', {
          indexStatus: 'Conflicted',
          worktreeStatus: 'Conflicted',
          isConflicted: true,
        }),
        makeFileEntry('src/feature-a.ts', {
          indexStatus: 'Modified',
          worktreeStatus: 'Modified',
        }),
      ],
      allowedActions: {
        hasStagedChanges: true,
        canCommit: false,
        canStage: true,
        canUnstage: true,
        canContinueOperation: false,
        canSkipOperation: false,
        canAbortOperation: true,
        canCreateBranchAtHead: true,
      },
    });

    const snapB = makeSnapshot({
      repoId: repoB,
      worktreePath: `/tmp/${repoB}`,
      gitDirPath: `/tmp/${repoB}/.git`,
      stateVersion: 2,
      indexVersion: 1,
      headOid: headB,
      files: [
        makeFileEntry('lib/service-b.ts', {
          indexStatus: 'Added',
          worktreeStatus: 'Unmodified',
        }),
      ],
      allowedActions: {
        hasStagedChanges: true,
        canCommit: true,
        canStage: false,
        canUnstage: true,
        canContinueOperation: false,
        canSkipOperation: false,
        canAbortOperation: false,
        canCreateBranchAtHead: true,
      },
    });

    const openEditorCalls: OpenInEditorRequest[] = [];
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
          return asIpcResult<T>(makeEmptyBookmarks());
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
          const targetSnap = req.path.includes(repoB) ? snapB : snapA;
          const res: WindowFocusResponse = {
            outcome: 'OpenedNew',
            windowLabel: req.preferredWindowLabel ?? 'main',
            repoId: targetSnap.repoId,
            canonicalWorktreePath: targetSnap.worktreePath,
            canonicalGitDirPath: targetSnap.gitDirPath,
            snapshot: structuredClone(targetSnap),
          };
          return asIpcResult<T>(res);
        }
        if (command === IPC_COMMANDS.REPO_LIST_REFS) {
          const req = readRequestArg<{ repoId: string }>(args);
          return asIpcResult<T>(makeSampleRefs(req.repoId, req.repoId === repoB ? headB : headA));
        }
        if (command === IPC_COMMANDS.REPO_GET_SNAPSHOT) {
          const id = readArgString(args, 'repoId');
          return asIpcResult<T>(structuredClone(id === repoB ? snapB : snapA));
        }
        if (command === IPC_COMMANDS.REPO_GET_DIFF) {
          const req = readRequestArg<DiffRequest>(args);
          return asIpcResult<T>(
            makeDiffResponse({
              repoId: req.repoId,
              repoPath: req.repoPath,
              basis: req.basis,
              stateVersion: req.stateVersion,
              indexVersion: req.indexVersion,
              requestId: req.requestId,
            }),
          );
        }
        if (command === IPC_COMMANDS.REPO_OPEN_IN_EDITOR) {
          const req = readRequestArg<OpenInEditorRequest>(args);
          openEditorCalls.push(req);
          const res: OpenInEditorResult = { repoId: req.repoId, path: req.path, opened: true };
          return asIpcResult<T>(res);
        }
        throw new Error(`Unexpected IPC command: ${command}`);
      },
    };
    setIpcTransportAdapter(transport);

    // 1. 核对 1280px 常规窗与 900px 窄窗布局契约与 WorkingCopySplit 比例安全边界
    const widths1280 = resolveLayoutColumnWidths(DEFAULT_MAIN_LAYOUT, 1280);
    const widths900 = resolveLayoutColumnWidths(DEFAULT_MAIN_LAYOUT, MIN_WINDOW_WIDTH);
    expect(widths1280.middleWidth).toBeGreaterThanOrEqual(MIN_MIDDLE_WIDTH);
    expect(widths900.middleWidth).toBeGreaterThanOrEqual(MIN_MIDDLE_WIDTH);
    expect(widths900.rightWidth).toBeGreaterThanOrEqual(MIN_RIGHT_PANEL_WIDTH);
    expect(clampComposerRatio(0.28, 600, 130, 120, 4)).toBeCloseTo(0.28, 3);
    expect(clampComposerRatio(0.95, 600, 130, 120, 4)).toBeLessThanOrEqual(0.75);

    const toolbarCss = fs.readFileSync(
      path.join(REPO_ROOT, 'src/components/working-copy/FileListToolbar.svelte'),
      'utf8',
    );
    expect(toolbarCss).toContain('flex-wrap: wrap;');
    expect(toolbarCss).toContain('var(--wc-toolbar-pad-x)');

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

      // 打开仓 A：编写草稿 + 验证 F2b 冲突文件外部编辑器打开 + 目录半选 + 双基准 Diff 联动
      await openRepoThroughToolbar(host, root, `/tmp/${repoA}`);

      const subjA = host.findByTestId(root, 'composer-subject-input')!;
      subjA.value = 'repo-a isolated draft';
      host.dispatchEvent(subjA, 'input');
      flushSync();

      const bannerOpenBtn = host.findByTestId(root, 'status-banner-open-editor')!;
      expect(bannerOpenBtn.getAttribute('data-editor-path')).toBe('src/conflict-a.ts');
      host.dispatchEvent(bannerOpenBtn, 'click');
      await flushAsyncTicks(6);
      expect(openEditorCalls).toEqual([{ repoId: repoA, path: 'src/conflict-a.ts' }]);

      // 验证工作区双基准上下文条已联动呈现
      expect(host.findByTestId(root, 'diff-basis-context-bar')).not.toBeNull();
      expect(host.findByTestId(root, 'file-list-dir-checkbox')).not.toBeNull();

      // 切换至仓 B：草稿隔离为空，独立编写仓 B 草稿
      await openRepoThroughToolbar(host, root, `/tmp/${repoB}`);
      const subjB = host.findByTestId(root, 'composer-subject-input')!;
      expect(subjB.value).toBe('');
      subjB.value = 'repo-b independent draft';
      host.dispatchEvent(subjB, 'input');
      flushSync();

      // 切回仓 A：仓 A 原草稿完整复原，零串稿
      await openRepoThroughToolbar(host, root, `/tmp/${repoA}`);
      expect(host.findByTestId(root, 'composer-subject-input')!.value).toBe(
        'repo-a isolated draft',
      );

      // 深浅主题切换验证关键工作区面板完整挂载
      for (const theme of ['dark', 'light'] as const) {
        document.documentElement.dataset.theme = theme;
        flushSync();
        expect(host.findByTestId(root, 'working-copy-file-list')).not.toBeNull();
        expect(host.findByTestId(root, 'composer-root')).not.toBeNull();
        expect(host.findByTestId(root, 'ai-controls-root')).not.toBeNull();
        expect(host.findByTestId(root, 'diff-viewer-toolbar')).not.toBeNull();
      }
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });
});
