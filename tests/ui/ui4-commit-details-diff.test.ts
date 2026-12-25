// UI-4（提交详情与 Diff）端到端 UI 回归测试
//
// 严格挂载真实生产 `CommitDetails.svelte`（含 Header / FilesPane / DiffPane / CommitAuthorAvatar / DiffViewer / ImageDiff / MetadataDiff），覆盖：
// 1. 固定信息层级（身份与引用 → 完整说明 → 父节点对比基准 → 变更文件与按需展开 Diff）、无外发邮箱本地头像、同/异提交者分层、引用徽标与可复制 SHA（含成功反馈、切提交自动重置、失败回退与无障碍状态播报）；
// 2. 合并提交父节点切换同步更新文件列表与 Diff、原文件缺失时正确切换，以及快速切父/切文件下旧请求不抢占且迟到图片句柄及时释放；
// 3. 变更文件按需展开/收起（点击与键盘 Enter/Space/方向键/Home/End）与大 Diff 摘要保护（folded_preview 默认折叠 + chunked_summary 按片增量展开）；
// 4. 完整保留文本分片、Unified/Split 切换、Ignore Whitespace、图片差异、纯权限变更（100644 → 100755）、纯重命名与二进制文件说明；
// 5. 常规 1280px 与 900px 窄窗布局防溢出结构断言及深浅主题切换对称性断言。

import fs from 'node:fs';
import path from 'node:path';
import { afterEach, describe, expect, it, vi } from 'vitest';
import {
  DEFAULT_MAIN_LAYOUT,
  MIN_RIGHT_PANEL_WIDTH,
  MIN_WINDOW_WIDTH,
  resolveLayoutColumnWidths,
  type DiffChunkSlice,
  type DiffLine,
  type DiffRequest,
  type DiffResponse,
} from '$lib/ipc';
import type {
  CommitDetailRequest,
  CommitDetailResponse,
  CommitFileEntry,
  RefTreeSnapshot,
} from '$lib/ipc_m11';
import { createCommitDetailsController } from '../../src/components/commit-list/commit-details-controller';
import {
  REPO_ROOT,
  compileClientSvelteComponent,
  createInMemorySvelteRenderer,
  decodeImageDimensionsFromBytes,
  flushMicrotasks,
  flushSync,
  makeValidPng,
  mount,
  unmount,
  type ImagePreviewRequestContext,
  type ResolvePreviewResult,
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

function makeOid(seed: number): string {
  return seed.toString(16).padStart(40, '0');
}

function makeFileEntry(
  repoPath: string,
  overrides: Partial<CommitFileEntry> = {},
): CommitFileEntry {
  return {
    repoPath,
    displayPath: overrides.displayPath ?? repoPath,
    oldPath: overrides.oldPath ?? null,
    status: overrides.status ?? 'Modified',
    additions: overrides.additions !== undefined ? overrides.additions : 4,
    deletions: overrides.deletions !== undefined ? overrides.deletions : 1,
  };
}

function makeCommitDetail(
  overrides: Partial<CommitDetailResponse> = {},
): CommitDetailResponse {
  const commitOid = overrides.commitOid ?? makeOid(401);
  const p1 = makeOid(400);
  const parentOids = overrides.parentOids ?? [p1];
  return {
    repoId: overrides.repoId ?? 'repo-ui4-e2e',
    requestId: overrides.requestId ?? 'req-detail-ui4',
    commitOid,
    selectedParentOid:
      overrides.selectedParentOid !== undefined
        ? overrides.selectedParentOid
        : (parentOids[0] ?? null),
    parentOids,
    parents:
      overrides.parents ??
      parentOids.map((oid, idx) => ({
        oid,
        shortOid: oid.slice(0, 7),
        subject: `parent commit #${idx + 1}`,
      })),
    subject: overrides.subject ?? 'feat(ui4): 重排提交详情层级与按需展开 Diff',
    body: overrides.body ?? '无多余嵌套边框，系统字体展示完整说明。',
    authorName: overrides.authorName ?? '风堇',
    authorEmail: overrides.authorEmail ?? 'hyacine@turret.local',
    authorTimestampSec: overrides.authorTimestampSec ?? 1_735_200_000,
    committerName: overrides.committerName ?? '风堇',
    committerEmail: overrides.committerEmail ?? 'hyacine@turret.local',
    committerTimestampSec: overrides.committerTimestampSec ?? 1_735_200_000,
    refBadges: overrides.refBadges ?? ['HEAD -> main', 'origin/main', 'tag: v1.4.0'],
    files: overrides.files ?? [makeFileEntry('src/details.ts')],
  };
}

function makeCommitDiff(overrides: Partial<DiffResponse> = {}): DiffResponse {
  const repoPath = overrides.repoPath ?? 'src/details.ts';
  const lines = overrides.lines ?? [
    {
      kind: 'Deletion',
      hunkId: 'hunk-0',
      oldLineNumber: 1,
      newLineNumber: null,
      content: 'const oldLabel = "legacy";',
    },
    {
      kind: 'Addition',
      hunkId: 'hunk-0',
      oldLineNumber: null,
      newLineNumber: 1,
      content: 'const nextLabel = "ui4";',
    },
  ];
  return {
    repoId: overrides.repoId ?? 'repo-ui4-e2e',
    repoPath,
    displayPath: overrides.displayPath ?? repoPath,
    basis: 'Commit',
    kind: overrides.kind ?? 'Text',
    stateVersion: overrides.stateVersion ?? 2,
    indexVersion: overrides.indexVersion ?? 1,
    requestId: overrides.requestId ?? 'req-diff-ui4',
    ignoreWhitespace: overrides.ignoreWhitespace ?? false,
    sourceFingerprint: overrides.sourceFingerprint ?? `fp-${repoPath}-${overrides.parentOid ?? 'root'}`,
    commitOid: overrides.commitOid ?? makeOid(401),
    parentOid: overrides.parentOid !== undefined ? overrides.parentOid : makeOid(400),
    totalLines: overrides.totalLines ?? lines.length,
    totalBytes: overrides.totalBytes ?? 140,
    maxLineChars: overrides.maxLineChars ?? 48,
    summaryOnly: overrides.summaryOnly ?? false,
    truncatedReasons: overrides.truncatedReasons ?? [],
    oldMode: overrides.oldMode !== undefined ? overrides.oldMode : '100644',
    newMode: overrides.newMode !== undefined ? overrides.newMode : '100644',
    oldPath: overrides.oldPath !== undefined ? overrides.oldPath : repoPath,
    newPath: overrides.newPath !== undefined ? overrides.newPath : repoPath,
    hunkCount: overrides.hunkCount ?? 1,
    chunkIndex: overrides.chunkIndex ?? 0,
    totalChunks: overrides.totalChunks ?? 1,
    offsetLines: overrides.offsetLines ?? 0,
    offsetBytes: overrides.offsetBytes ?? 0,
    lines,
    chunks: overrides.chunks ?? [],
    contentText: overrides.contentText ?? null,
    imageDiff: overrides.imageDiff ?? null,
  };
}

function makeDiffLines(hunkId: string, count: number, startLine = 1): DiffLine[] {
  return Array.from({ length: count }, (_, idx) => ({
    kind: idx % 2 === 0 ? 'Context' : 'Addition',
    hunkId,
    oldLineNumber: idx % 2 === 0 ? startLine + idx : null,
    newLineNumber: startLine + idx,
    content: `const ${hunkId.replace('-', '_')}_row_${idx} = ${idx};`,
  }));
}

function makeSampleRefs(headOid: string): RefTreeSnapshot {
  return {
    repoId: 'repo-ui4-e2e',
    stateVersion: 2,
    headRef: 'refs/heads/main',
    headOid,
    dirty: false,
    lastFetchTimestampMs: 1_735_200_100_000,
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
      {
        fullName: 'refs/heads/feature/ui4',
        shortName: 'feature/ui4',
        kind: 'LocalBranch',
        targetOid: headOid,
        isHead: false,
        upstreamFullName: null,
        aheadBehind: null,
        remoteName: null,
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
    tags: [
      {
        fullName: 'refs/tags/v1.4.0',
        shortName: 'v1.4.0',
        kind: 'Tag',
        targetOid: headOid,
        isHead: false,
        upstreamFullName: null,
        aheadBehind: null,
        remoteName: null,
      },
    ],
  };
}

afterEach(() => {
  vi.restoreAllMocks();
  if (typeof document !== 'undefined' && document.documentElement?.dataset) {
    delete document.documentElement.dataset.theme;
  }
});

describe('UI-4 · 提交详情与 Diff 端到端 UI 回归验收', () => {
  it('1. 完整身份区（无外发邮箱本地头像、同/异提交者分层）、四类引用徽标、长说明折叠、可复制 SHA 与切换提交重置反馈', async () => {
    const commitSameOid = makeOid(410);
    const commitDistinctOid = makeOid(411);
    const longBody = Array.from({ length: 10 }, (_, idx) => `详细提交说明第 ${idx + 1} 行`).join('\n');

    const copiedHistory: string[] = [];
    let shouldFailCopy = false;
    let pendingCopyDeferred: Deferred<void> | null = null;

    const controller = createCommitDetailsController({
      detailFetcher: async (req) => {
        if (req.commitOid === commitSameOid) {
          return makeCommitDetail({
            repoId: req.repoId,
            requestId: req.requestId,
            commitOid: commitSameOid,
            authorName: '风堇',
            authorEmail: 'hyacine@turret.local',
            committerName: '风堇',
            committerEmail: 'hyacine@turret.local',
            body: longBody,
            refBadges: ['HEAD -> main', 'feature/ui4', 'origin/main', 'tag: v1.4.0'],
          });
        }
        return makeCommitDetail({
          repoId: req.repoId,
          requestId: req.requestId,
          commitOid: commitDistinctOid,
          authorName: 'Alice Dev',
          authorEmail: 'alice@turret.local',
          committerName: 'Bob Maintainer',
          committerEmail: 'bob@turret.local',
          committerTimestampSec: 1_735_200_600,
          subject: 'fix: distinct committer test',
          body: '短正文说明',
          refBadges: ['feature/ui4'],
        });
      },
      diffFetcher: async (req) =>
        makeCommitDiff({
          repoId: req.repoId,
          repoPath: req.repoPath,
          requestId: req.requestId,
          commitOid: req.commitOid,
          parentOid: req.parentOid ?? null,
        }),
    });

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const root = host.createHostRoot();
    let mounted: Record<string, unknown> | null = null;

    try {
      const ClientCommitDetails = await compileClientSvelteComponent<Record<string, unknown>>(
        'src/components/commit-list/CommitDetails.svelte',
        host.renderer,
      );
      mounted = mount(ClientCommitDetails, {
        target: root,
        renderer: host.renderer,
        props: {
          controller,
          repoId: 'repo-ui4-e2e',
          commitOid: commitSameOid,
          refs: makeSampleRefs(commitSameOid),
          copyText: async (text: string) => {
            if (pendingCopyDeferred !== null) {
              const active = pendingCopyDeferred;
              pendingCopyDeferred = null;
              await active.promise;
            }
            if (shouldFailCopy) {
              throw new Error('剪贴板访问被拒绝');
            }
            copiedHistory.push(text);
          },
        },
      });
      await flushAsyncTicks();

      // (1) 验证固定信息层级 DOM 顺序：身份与引用 → 完整说明 → 父节点 → 变更文件 → Diff
      const headerEl = host.findByTestId(root, 'commit-details-header')!;
      const headerSectionTestIds = headerEl
        .querySelectorAll('section')
        .map((node) => node.getAttribute('data-testid'))
        .filter((id): id is string => id !== null);
      expect(headerSectionTestIds).toEqual([
        'commit-detail-identity-section',
        'commit-detail-message',
        'commit-parent-selector',
      ]);

      // (2) 验证本地确定性作者头像占位：零 <img>、正确中文缩写、同提交者精简呈现
      expect(root.querySelectorAll('img')).toHaveLength(0);
      const avatars = host.findAllByTestId(root, 'commit-author-avatar');
      expect(avatars).toHaveLength(1);
      expect(host.getTextContent(avatars[0]).trim()).toBe('风堇');
      expect(host.findByTestId(root, 'commit-detail-committer')!.getAttribute('data-committer-distinct')).toBe(
        'false',
      );
      expect(host.getTextContent(host.findByTestId(root, 'commit-detail-author')!)).toContain(
        'hyacine@turret.local',
      );

      // (3) 验证四类引用徽标（head / local / remote / tag）
      const badges = host.findAllByTestId(root, 'commit-detail-ref-badge');
      expect(badges.map((b) => b.getAttribute('data-badge-kind'))).toEqual([
        'head',
        'local',
        'remote',
        'tag',
      ]);

      // (4) 验证长说明默认折叠且可按需展开/收起
      const bodyEl = host.findByTestId(root, 'commit-detail-body')!;
      expect(bodyEl.getAttribute('data-body-collapsed')).toBe('true');
      const bodyToggleBtn = host.findByTestId(root, 'commit-body-toggle-btn')!;
      expect(bodyToggleBtn.getAttribute('aria-expanded')).toBe('false');
      host.dispatchEvent(bodyToggleBtn, 'click');
      flushSync();
      expect(host.findByTestId(root, 'commit-detail-body')!.getAttribute('data-body-collapsed')).toBe(
        'false',
      );
      expect(bodyToggleBtn.getAttribute('aria-expanded')).toBe('true');

      // (5) 一键复制完整 SHA：视觉状态 + 无障碍 role="status" / aria-live="polite" 常驻播报
      const copyBtn = host.findByTestId(root, 'commit-copy-sha-btn')!;
      const copyStatus = host.findByTestId(root, 'commit-copy-sha-status')!;
      expect(copyStatus.getAttribute('role')).toBe('status');
      expect(copyStatus.getAttribute('aria-live')).toBe('polite');
      expect(copyStatus.getAttribute('data-copy-state')).toBe('idle');
      expect(copyStatus.getAttribute('class') ?? '').toContain('copy-status-idle');

      host.dispatchEvent(copyBtn, 'click');
      await flushAsyncTicks();
      expect(copiedHistory).toEqual([commitSameOid]);
      expect(copyBtn.getAttribute('data-copy-state')).toBe('copied');
      expect(copyStatus.getAttribute('class') ?? '').not.toContain('copy-status-idle');
      expect(host.getTextContent(copyBtn)).toContain('已复制');
      expect(host.getTextContent(copyStatus)).toContain(commitSameOid.slice(0, 7));

      // (6) 切换到新提交后：自动重置复制反馈状态（绝不残留上一条提交的“已复制”），且异提交者清晰分层展示双头像
      await controller.setCommit({ repoId: 'repo-ui4-e2e', commitOid: commitDistinctOid });
      await flushAsyncTicks();

      const nextCopyBtn = host.findByTestId(root, 'commit-copy-sha-btn')!;
      const nextCopyStatus = host.findByTestId(root, 'commit-copy-sha-status')!;
      expect(nextCopyBtn.getAttribute('data-copy-state')).toBe('idle');
      expect(host.getTextContent(nextCopyBtn)).toContain('复制 SHA');
      expect(host.getTextContent(nextCopyStatus).trim()).toBe('');

      const distinctCommitter = host.findByTestId(root, 'commit-detail-committer')!;
      expect(distinctCommitter.getAttribute('data-committer-distinct')).toBe('true');
      expect(host.getTextContent(distinctCommitter)).toContain('Bob Maintainer');
      expect(host.getTextContent(distinctCommitter)).toContain('bob@turret.local');
      expect(host.findAllByTestId(root, 'commit-author-avatar')).toHaveLength(2);
      expect(host.findByTestId(root, 'commit-body-toggle-btn')).toBeNull();

      // (7) 剪贴板失败时显示明确失败回退提示与无障碍播报
      shouldFailCopy = true;
      host.dispatchEvent(nextCopyBtn, 'click');
      await flushAsyncTicks();
      expect(nextCopyBtn.getAttribute('data-copy-state')).toBe('failed');
      expect(host.getTextContent(nextCopyBtn)).toContain('复制失败');
      expect(host.getTextContent(nextCopyStatus)).toContain('手动选中');

      // (8) 异步复制挂起期间切回另一条提交，旧复制随后完成绝不回填污染新提交状态
      shouldFailCopy = false;
      const slowCopy = createDeferred<void>();
      pendingCopyDeferred = slowCopy;
      host.dispatchEvent(nextCopyBtn, 'click');
      await controller.setCommit({ repoId: 'repo-ui4-e2e', commitOid: commitSameOid });
      await flushAsyncTicks();
      slowCopy.resolve(undefined);
      await flushAsyncTicks();
      expect(host.findByTestId(root, 'commit-copy-sha-btn')!.getAttribute('data-copy-state')).toBe(
        'idle',
      );
      expect(host.getTextContent(host.findByTestId(root, 'commit-copy-sha-status')!).trim()).toBe(
        '',
      );
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      controller.dispose();
      restoreGlobals();
    }
  });

  it('2. 合并提交父节点切换同步更新文件列表与 Diff，快切父节点/文件时旧请求不抢占且迟到图片句柄立即释放', async () => {
    const mergeOid = makeOid(420);
    const p1 = makeOid(421);
    const p2 = makeOid(422);

    const diffDeferreds = new Map<string, Deferred<DiffResponse>>();
    const diffReqs = new Map<string, DiffRequest>();
    const releasedHandles: string[] = [];

    const controller = createCommitDetailsController({
      detailFetcher: async (req: CommitDetailRequest) => {
        const chosenParent = req.parentOid ?? p1;
        return makeCommitDetail({
          repoId: req.repoId,
          requestId: req.requestId,
          commitOid: mergeOid,
          selectedParentOid: chosenParent,
          parentOids: [p1, p2],
          parents: [
            { oid: p1, shortOid: p1.slice(0, 7), subject: 'mainline parent' },
            { oid: p2, shortOid: p2.slice(0, 7), subject: 'feature parent' },
          ],
          files:
            chosenParent === p1
              ? [makeFileEntry('assets/p1-old.png', { additions: null, deletions: null })]
              : [makeFileEntry('src/p2-only.ts', { status: 'Added', additions: 12, deletions: 0 })],
        });
      },
      diffFetcher: (req: DiffRequest) => {
        const key = `${req.parentOid ?? 'null'}|${req.repoPath}`;
        diffReqs.set(key, req);
        const deferred = createDeferred<DiffResponse>();
        diffDeferreds.set(key, deferred);
        return deferred.promise;
      },
      releasePreview: (handle) => {
        releasedHandles.push(handle);
      },
    });

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const root = host.createHostRoot();
    let mounted: Record<string, unknown> | null = null;

    try {
      const ClientCommitDetails = await compileClientSvelteComponent<Record<string, unknown>>(
        'src/components/commit-list/CommitDetails.svelte',
        host.renderer,
      );
      mounted = mount(ClientCommitDetails, {
        target: root,
        renderer: host.renderer,
        props: {
          controller,
          repoId: 'repo-ui4-race',
          commitOid: mergeOid,
        },
      });
      await flushAsyncTicks();

      // P1 已落定详情，但其图片 Diff 仍在途
      expect(host.findByTestId(root, 'commit-parent-option-0')!.getAttribute('aria-pressed')).toBe(
        'true',
      );
      expect(host.findByTestId(root, 'commit-parent-option-1')!.getAttribute('aria-pressed')).toBe(
        'false',
      );
      expect(host.findByTestId(root, 'commit-file-row')!.getAttribute('data-repo-path')).toBe(
        'assets/p1-old.png',
      );

      // 点击 P2：同步切换父节点、文件列表与 Diff
      host.dispatchEvent(host.findByTestId(root, 'commit-parent-option-1')!, 'click');
      await flushAsyncTicks();

      expect(host.findByTestId(root, 'commit-parent-option-0')!.getAttribute('aria-pressed')).toBe(
        'false',
      );
      expect(host.findByTestId(root, 'commit-parent-option-1')!.getAttribute('aria-pressed')).toBe(
        'true',
      );
      expect(host.findByTestId(root, 'commit-file-row')!.getAttribute('data-repo-path')).toBe(
        'src/p2-only.ts',
      );

      // P2 的文件 Diff 先返回
      const p2Key = `${p2}|src/p2-only.ts`;
      const p2Req = diffReqs.get(p2Key)!;
      diffDeferreds.get(p2Key)!.resolve(
        makeCommitDiff({
          repoId: 'repo-ui4-race',
          repoPath: 'src/p2-only.ts',
          commitOid: mergeOid,
          parentOid: p2,
          requestId: p2Req.requestId,
          lines: [
            {
              kind: 'Addition',
              hunkId: 'hunk-0',
              oldLineNumber: null,
              newLineNumber: 1,
              content: 'export const fromParentTwo = true;',
            },
          ],
        }),
      );
      await flushAsyncTicks();
      expect(host.getTextContent(root)).toContain('export const fromParentTwo = true;');

      // 迟到的 P1 图片 Diff 到达 -> 绝不抢占 P2 视图，且立即释放迟到图片预览句柄
      const p1Key = `${p1}|assets/p1-old.png`;
      const p1Req = diffReqs.get(p1Key)!;
      diffDeferreds.get(p1Key)!.resolve(
        makeCommitDiff({
          repoId: 'repo-ui4-race',
          repoPath: 'assets/p1-old.png',
          kind: 'Image',
          commitOid: mergeOid,
          parentOid: p1,
          requestId: p1Req.requestId,
          lines: [],
          imageDiff: {
            oldSide: {
              fingerprint: 'fp-stale-p1-old',
              previewHandle: 'stale-p1-handle-old',
              width: 32,
              height: 32,
              byteSize: 256,
              format: 'png',
            },
            newSide: {
              fingerprint: 'fp-stale-p1-new',
              previewHandle: 'stale-p1-handle-new',
              width: 32,
              height: 32,
              byteSize: 256,
              format: 'png',
            },
          },
        }),
      );
      await flushAsyncTicks();

      expect(host.getTextContent(root)).toContain('export const fromParentTwo = true;');
      expect(host.findByTestId(root, 'commit-file-row')!.getAttribute('data-repo-path')).toBe(
        'src/p2-only.ts',
      );
      expect(releasedHandles).toEqual(['stale-p1-handle-old', 'stale-p1-handle-new']);
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      controller.dispose();
      restoreGlobals();
    }
  });

  it('3. 变更文件按需展开/收起（点击与键盘 Enter/Space/方向键/Home/End）与大 Diff 摘要保护（默认折叠 + 分片逐片按需展开）', async () => {
    const commitOid = makeOid(430);
    const parentOid = makeOid(429);

    const chunk0: DiffChunkSlice = {
      hunkId: 'hunk-0',
      hunkIndex: 0,
      chunkIndex: 0,
      totalChunks: 1,
      offsetLines: 0,
      offsetBytes: 0,
      lineCount: 2,
      byteSize: 80,
    };
    const chunk1: DiffChunkSlice = {
      hunkId: 'hunk-1',
      hunkIndex: 1,
      chunkIndex: 0,
      totalChunks: 1,
      offsetLines: 0,
      offsetBytes: 0,
      lineCount: 2,
      byteSize: 80,
    };

    const bigLines: DiffLine[] = Array.from({ length: 450 }, (_, idx) => ({
      kind: 'Addition',
      hunkId: 'hunk-0',
      oldLineNumber: null,
      newLineNumber: idx + 1,
      content: `const bigGeneratedRow_${idx} = ${idx};`,
    }));

    const chunkRequests: Array<{ hunkIndex: number | null | undefined; chunkIndex: number | null | undefined }> = [];

    const controller = createCommitDetailsController({
      detailFetcher: async (req) =>
        makeCommitDetail({
          repoId: req.repoId,
          requestId: req.requestId,
          commitOid,
          selectedParentOid: parentOid,
          parentOids: [parentOid],
          files: [
            makeFileEntry('src/normal.ts', {
              status: 'Renamed',
              oldPath: 'src/normal-old.ts',
              additions: 3,
              deletions: 1,
            }),
            makeFileEntry('src/large-folded.ts', { additions: 450, deletions: 0 }),
            makeFileEntry('src/huge-chunked.ts', { additions: 4000, deletions: 200 }),
          ],
        }),
      diffFetcher: async (req) => {
        if (req.repoPath === 'src/large-folded.ts') {
          return makeCommitDiff({
            repoId: req.repoId,
            repoPath: req.repoPath,
            commitOid,
            parentOid,
            requestId: req.requestId,
            totalLines: 450,
            totalBytes: 42_000,
            lines: bigLines,
          });
        }
        if (req.repoPath === 'src/huge-chunked.ts') {
          if (req.hunkIndex !== undefined && req.hunkIndex !== null) {
            chunkRequests.push({ hunkIndex: req.hunkIndex, chunkIndex: req.chunkIndex });
            return makeCommitDiff({
              repoId: req.repoId,
              repoPath: req.repoPath,
              commitOid,
              parentOid,
              requestId: req.requestId,
              sourceFingerprint: 'fp-huge-chunked',
              summaryOnly: false,
              hunkCount: 1,
              chunkIndex: req.chunkIndex ?? 0,
              chunks: [req.hunkIndex === 0 ? chunk0 : chunk1],
              lines: [
                {
                  kind: 'Addition',
                  hunkId: req.hunkIndex === 0 ? 'hunk-0' : 'hunk-1',
                  oldLineNumber: null,
                  newLineNumber: req.hunkIndex === 0 ? 10 : 80,
                  content:
                    req.hunkIndex === 0
                      ? 'const chunkZeroLoaded = true;'
                      : 'const chunkOneLoaded = true;',
                },
              ],
            });
          }
          return makeCommitDiff({
            repoId: req.repoId,
            repoPath: req.repoPath,
            commitOid,
            parentOid,
            requestId: req.requestId,
            sourceFingerprint: 'fp-huge-chunked',
            summaryOnly: true,
            truncatedReasons: ['MaxLines'],
            totalLines: 4200,
            totalBytes: 620_000,
            hunkCount: 2,
            totalChunks: 2,
            lines: [],
            chunks: [chunk0, chunk1],
          });
        }
        return makeCommitDiff({
          repoId: req.repoId,
          repoPath: 'src/normal.ts',
          oldPath: 'src/normal-old.ts',
          newPath: 'src/normal.ts',
          commitOid,
          parentOid,
          requestId: req.requestId,
        });
      },
    });

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const root = host.createHostRoot();
    let mounted: Record<string, unknown> | null = null;

    try {
      const ClientCommitDetails = await compileClientSvelteComponent<Record<string, unknown>>(
        'src/components/commit-list/CommitDetails.svelte',
        host.renderer,
      );
      mounted = mount(ClientCommitDetails, {
        target: root,
        renderer: host.renderer,
        props: {
          controller,
          repoId: 'repo-ui4-expand',
          commitOid,
        },
      });
      await flushAsyncTicks();

      const rows = host.findAllByTestId(root, 'commit-file-row');
      expect(rows).toHaveLength(3);
      expect(host.getTextContent(rows[0])).toContain('src/normal-old.ts →');
      expect(rows[0].getAttribute('data-file-expanded')).toBe('true');
      expect(
        host.findByTestId(root, 'commit-files-toggle-diff-btn')!.getAttribute('aria-expanded'),
      ).toBe('true');
      expect(host.findByTestId(root, 'diff-viewer-root')).not.toBeNull();

      // (1) 再次点击当前已选中的文件行 -> 收起 Diff，不挂载 DiffViewer；点击展开按钮恢复
      host.dispatchEvent(rows[0], 'click');
      flushSync();
      expect(rows[0].getAttribute('data-file-expanded')).toBe('false');
      expect(
        host.findByTestId(root, 'commit-files-toggle-diff-btn')!.getAttribute('aria-expanded'),
      ).toBe('false');
      expect(host.findByTestId(root, 'commit-diff-collapsed')).not.toBeNull();
      expect(host.findByTestId(root, 'diff-viewer-root')).toBeNull();

      host.dispatchEvent(host.findByTestId(root, 'commit-file-expand-diff-btn')!, 'click');
      flushSync();
      expect(rows[0].getAttribute('data-file-expanded')).toBe('true');
      expect(
        host.findByTestId(root, 'commit-files-toggle-diff-btn')!.getAttribute('aria-expanded'),
      ).toBe('true');
      expect(host.findByTestId(root, 'diff-viewer-root')).not.toBeNull();

      // (2) 键盘 Enter / Space 切换当前文件展开与收起，ArrowDown 切换至大 Diff 文件
      const filesList = host.findByTestId(root, 'commit-files-list')!;
      host.dispatchEvent(filesList, 'keydown', { key: 'Enter' });
      flushSync();
      expect(rows[0].getAttribute('data-file-expanded')).toBe('false');
      expect(
        host.findByTestId(root, 'commit-files-toggle-diff-btn')!.getAttribute('aria-expanded'),
      ).toBe('false');
      host.dispatchEvent(filesList, 'keydown', { key: ' ' });
      flushSync();
      expect(rows[0].getAttribute('data-file-expanded')).toBe('true');
      expect(
        host.findByTestId(root, 'commit-files-toggle-diff-btn')!.getAttribute('aria-expanded'),
      ).toBe('true');

      // (3) ArrowDown 切到 450 行大文本 Diff：默认呈现 folded_preview 摘要卡片，0 行代码挂载
      host.dispatchEvent(filesList, 'keydown', { key: 'ArrowDown' });
      await flushAsyncTicks();
      const foldedSummary = host.findByTestId(root, 'commit-large-diff-summary')!;
      expect(foldedSummary.getAttribute('data-large-diff-mode')).toBe('folded_preview');
      expect(host.getTextContent(foldedSummary)).toContain('450 行');
      expect(host.findAllByTestId(root, 'diff-line-row')).toHaveLength(0);

      // 点击「展开查看差异」按需渲染，并支持「收起差异」再次折叠
      host.dispatchEvent(host.findByTestId(root, 'commit-large-diff-expand-btn')!, 'click');
      flushSync();
      expect(host.findAllByTestId(root, 'diff-line-row').length).toBeGreaterThan(0);
      expect(host.findByTestId(root, 'commit-large-diff-collapse-btn')).not.toBeNull();

      host.dispatchEvent(host.findByTestId(root, 'commit-large-diff-collapse-btn')!, 'click');
      flushSync();
      expect(host.findAllByTestId(root, 'diff-line-row')).toHaveLength(0);

      // (4) End 键跳至分片超大 Diff：默认展示 chunked_summary 摘要保护且按片增量展开，不一次拉全部分片
      host.dispatchEvent(filesList, 'keydown', { key: 'End' });
      await flushAsyncTicks();
      const chunkedSummary = host.findByTestId(root, 'commit-large-diff-summary')!;
      expect(chunkedSummary.getAttribute('data-large-diff-mode')).toBe('chunked_summary');
      expect(host.findAllByTestId(root, 'diff-line-row')).toHaveLength(0);

      // 点击摘要卡片「展开首个分片」-> 仅展开 Hunk 0，Hunk 1 尚未加载
      host.dispatchEvent(host.findByTestId(root, 'commit-large-diff-expand-btn')!, 'click');
      await flushAsyncTicks();
      expect(chunkRequests).toEqual([{ hunkIndex: 0, chunkIndex: 0 }]);
      expect(host.getTextContent(root)).toContain('const chunkZeroLoaded = true;');
      expect(host.getTextContent(root)).not.toContain('const chunkOneLoaded = true;');

      // 再次点击「展开下一分片」-> 增量加载 Hunk 1，两片共存
      host.dispatchEvent(host.findByTestId(root, 'commit-large-diff-expand-btn')!, 'click');
      await flushAsyncTicks();
      expect(chunkRequests).toEqual([
        { hunkIndex: 0, chunkIndex: 0 },
        { hunkIndex: 1, chunkIndex: 0 },
      ]);
      expect(host.getTextContent(root)).toContain('const chunkZeroLoaded = true;');
      expect(host.getTextContent(root)).toContain('const chunkOneLoaded = true;');

      // Home 键回到首文件
      host.dispatchEvent(filesList, 'keydown', { key: 'Home' });
      await flushAsyncTicks();
      expect(controller.getState().selectedFilePath).toBe('src/normal.ts');
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      controller.dispose();
      restoreGlobals();
    }
  });

  it('4. 完整保留 Unified/Split 切换、Ignore Whitespace、图片差异、纯权限变更（100644 → 100755）、纯重命名与二进制文件说明', async () => {
    const commitOid = makeOid(440);
    const parentOid = makeOid(439);
    const diffCalls: DiffRequest[] = [];
    const releasedHandles: string[] = [];

    const controller = createCommitDetailsController({
      detailFetcher: async (req) =>
        makeCommitDetail({
          repoId: req.repoId,
          requestId: req.requestId,
          commitOid,
          selectedParentOid: parentOid,
          parentOids: [parentOid],
          files: [
            makeFileEntry('src/code.ts'),
            makeFileEntry('scripts/deploy.sh', { additions: 0, deletions: 0 }),
            makeFileEntry('docs/new-guide.md', {
              status: 'Renamed',
              oldPath: 'docs/old-guide.md',
              additions: 0,
              deletions: 0,
            }),
            makeFileEntry('assets/archive.bin', { additions: null, deletions: null }),
            makeFileEntry('assets/icon.png', { additions: null, deletions: null }),
          ],
        }),
      diffFetcher: async (req) => {
        diffCalls.push(req);
        if (req.repoPath === 'scripts/deploy.sh') {
          return makeCommitDiff({
            repoId: req.repoId,
            repoPath: req.repoPath,
            commitOid,
            parentOid,
            requestId: req.requestId,
            ignoreWhitespace: req.ignoreWhitespace,
            kind: 'ModeOnly',
            oldMode: '100644',
            newMode: '100755',
            lines: [],
            hunkCount: 0,
          });
        }
        if (req.repoPath === 'docs/new-guide.md') {
          return makeCommitDiff({
            repoId: req.repoId,
            repoPath: req.repoPath,
            commitOid,
            parentOid,
            requestId: req.requestId,
            ignoreWhitespace: req.ignoreWhitespace,
            kind: 'RenameOnly',
            oldPath: 'docs/old-guide.md',
            newPath: 'docs/new-guide.md',
            lines: [],
            hunkCount: 0,
          });
        }
        if (req.repoPath === 'assets/archive.bin') {
          return makeCommitDiff({
            repoId: req.repoId,
            repoPath: req.repoPath,
            commitOid,
            parentOid,
            requestId: req.requestId,
            ignoreWhitespace: req.ignoreWhitespace,
            kind: 'Binary',
            totalBytes: 4096,
            lines: [],
            hunkCount: 0,
            contentText: '二进制归档文件已变更，省略原始文本 Diff。',
          });
        }
        if (req.repoPath === 'assets/icon.png') {
          return makeCommitDiff({
            repoId: req.repoId,
            repoPath: req.repoPath,
            commitOid,
            parentOid,
            requestId: req.requestId,
            ignoreWhitespace: req.ignoreWhitespace,
            kind: 'Image',
            lines: [],
            hunkCount: 0,
            imageDiff: {
              oldSide: {
                fingerprint: 'fp-icon-old',
                previewHandle: 'icon-handle-old',
                width: 64,
                height: 64,
                byteSize: 1024,
                format: 'png',
              },
              newSide: {
                fingerprint: 'fp-icon-new',
                previewHandle: 'icon-handle-new',
                width: 128,
                height: 128,
                byteSize: 2048,
                format: 'png',
              },
            },
          });
        }
        return makeCommitDiff({
          repoId: req.repoId,
          repoPath: req.repoPath,
          commitOid,
          parentOid,
          requestId: req.requestId,
          ignoreWhitespace: req.ignoreWhitespace,
        });
      },
      releasePreview: (handle) => {
        releasedHandles.push(handle);
      },
    });

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const root = host.createHostRoot();
    let mounted: Record<string, unknown> | null = null;

    try {
      const ClientCommitDetails = await compileClientSvelteComponent<Record<string, unknown>>(
        'src/components/commit-list/CommitDetails.svelte',
        host.renderer,
      );
      mounted = mount(ClientCommitDetails, {
        target: root,
        renderer: host.renderer,
        props: {
          controller,
          repoId: 'repo-ui4-kinds',
          commitOid,
        },
      });
      await flushAsyncTicks();

      // (1) Unified -> Split 切换与 Ignore Whitespace 切换
      host.dispatchEvent(host.findByTestId(root, 'diff-view-split')!, 'click');
      flushSync();
      expect(host.findByTestId(root, 'diff-viewer-root')!.getAttribute('data-view-mode')).toBe(
        'split',
      );
      host.dispatchEvent(host.findByTestId(root, 'diff-view-unified')!, 'click');
      flushSync();
      expect(host.findByTestId(root, 'diff-viewer-root')!.getAttribute('data-view-mode')).toBe(
        'unified',
      );

      host.dispatchEvent(host.findByTestId(root, 'diff-ignore-whitespace-toggle')!, 'click');
      await flushAsyncTicks();
      expect(diffCalls.some((c) => c.repoPath === 'src/code.ts' && c.ignoreWhitespace === true)).toBe(
        true,
      );
      expect(host.findByTestId(root, 'unified-diff-ignore-whitespace-banner')).not.toBeNull();

      const rows = host.findAllByTestId(root, 'commit-file-row');

      // (2) 纯权限变更（100644 -> 100755）
      host.dispatchEvent(rows[1], 'click');
      await flushAsyncTicks();
      expect(host.findByTestId(root, 'diff-fallback-metadata')).not.toBeNull();
      expect(host.getTextContent(root)).toContain('100644');
      expect(host.getTextContent(root)).toContain('100755');
      expect(rows[1].getAttribute('data-file-kind-hint')).toBe('mode_only');

      // (3) 纯重命名
      host.dispatchEvent(rows[2], 'click');
      await flushAsyncTicks();
      expect(host.findByTestId(root, 'diff-fallback-metadata')).not.toBeNull();
      expect(host.getTextContent(root)).toContain('docs/old-guide.md');
      expect(host.getTextContent(root)).toContain('docs/new-guide.md');

      // (4) 二进制文件说明
      host.dispatchEvent(rows[3], 'click');
      await flushAsyncTicks();
      expect(host.findByTestId(root, 'diff-fallback-binary')).not.toBeNull();
      expect(host.getTextContent(host.findByTestId(root, 'diff-binary-summary-text')!)).toContain(
        '二进制归档文件已变更',
      );

      // (5) 图片差异展示及切回文本后及时回收图片预览句柄
      host.dispatchEvent(rows[4], 'click');
      await flushAsyncTicks();
      expect(host.findByTestId(root, 'diff-fallback-image')).not.toBeNull();
      expect(rows[4].getAttribute('data-file-kind-hint')).toBe('image');

      host.dispatchEvent(rows[0], 'click');
      await flushAsyncTicks();
      expect(releasedHandles).toEqual(['icon-handle-old', 'icon-handle-new']);
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      controller.dispose();
      restoreGlobals();
    }
  });

  it('5. 常规 1280px 与 900px 窄窗布局结构无溢出约束与深浅主题对称切换验收', async () => {
    // 1. 核对 1280px 常规窗与 900px 窄窗右栏最小宽度契约
    const widths1280 = resolveLayoutColumnWidths(DEFAULT_MAIN_LAYOUT, 1280);
    const widths900 = resolveLayoutColumnWidths(DEFAULT_MAIN_LAYOUT, MIN_WINDOW_WIDTH);
    expect(widths1280.rightWidth).toBeGreaterThanOrEqual(MIN_RIGHT_PANEL_WIDTH);
    expect(widths900.rightWidth).toBeGreaterThanOrEqual(MIN_RIGHT_PANEL_WIDTH);
    expect(widths900.sidebarWidth + widths900.middleWidth + widths900.rightWidth + widths900.splitterWidth).toBe(
      MIN_WINDOW_WIDTH,
    );

    // 2. 核对 UI-4 组件关键防横向溢出布局约束（min-width: 0、flex-wrap: wrap、ellipsis、overflow-wrap）
    const headerCss = fs.readFileSync(
      path.join(REPO_ROOT, 'src/components/commit-list/CommitDetailsHeader.svelte'),
      'utf8',
    );
    const parentBarCss = fs.readFileSync(
      path.join(REPO_ROOT, 'src/components/commit-list/CommitDetailsParentBar.svelte'),
      'utf8',
    );
    const filesCss = fs.readFileSync(
      path.join(REPO_ROOT, 'src/components/commit-list/CommitDetailsFilesPane.svelte'),
      'utf8',
    );
    const diffToolbarCss = fs.readFileSync(
      path.join(REPO_ROOT, 'src/components/diff-viewer/DiffViewerToolbar.svelte'),
      'utf8',
    );

    expect(headerCss).toContain('flex-wrap: wrap;');
    expect(headerCss).toContain('overflow-wrap: anywhere;');
    expect(parentBarCss).toContain('max-width: var(--details-parent-subject-max-width);');
    expect(parentBarCss).toContain('flex-wrap: wrap;');
    expect(filesCss).toContain('text-overflow: ellipsis;');
    expect(filesCss).toContain('overflow-x: hidden;');
    expect(diffToolbarCss).toContain('var(--details-toolbar-identity-min-width)');
    expect(diffToolbarCss).toContain('max-width: 100%;');

    // 3. 挂载深色与浅色主题下的提交详情，核对根容器语义属性与完整渲染
    const detail = makeCommitDetail();
    const diff = makeCommitDiff();
    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const root = host.createHostRoot();
    let mounted: Record<string, unknown> | null = null;

    try {
      const ClientCommitDetails = await compileClientSvelteComponent<Record<string, unknown>>(
        'src/components/commit-list/CommitDetails.svelte',
        host.renderer,
      );

      for (const themeMode of ['dark', 'light'] as const) {
        document.documentElement.dataset.theme = themeMode;
        mounted = mount(ClientCommitDetails, {
          target: root,
          renderer: host.renderer,
          props: {
            detail,
            diff,
            theme: themeMode,
          },
        });
        flushSync();

        expect(host.findByTestId(root, 'commit-details-root')).not.toBeNull();
        expect(host.findByTestId(root, 'commit-detail-identity-section')).not.toBeNull();
        expect(host.findByTestId(root, 'commit-detail-sha')).not.toBeNull();
        expect(host.findByTestId(root, 'commit-copy-sha-btn')).not.toBeNull();
        expect(host.findByTestId(root, 'commit-parent-selector')).not.toBeNull();
        expect(host.findByTestId(root, 'commit-files-list')).not.toBeNull();
        expect(host.findByTestId(root, 'diff-viewer-toolbar')).not.toBeNull();

        await unmount(mounted);
        mounted = null;
      }
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  it('6. [P1-1] 真实后端形态的多 Hunk 小文本直接渲染且无“分片大差异”标签；单 Hunk 多片与未全量单分片触发折叠保护且计数准确', async () => {
    const commitOid = makeOid(460);
    const parentOid = makeOid(459);

    const multiHunkSmallSlices: DiffChunkSlice[] = [
      {
        hunkId: 'hunk-0',
        hunkIndex: 0,
        chunkIndex: 0,
        totalChunks: 1,
        offsetLines: 0,
        offsetBytes: 0,
        lineCount: 4,
        byteSize: 120,
      },
      {
        hunkId: 'hunk-1',
        hunkIndex: 1,
        chunkIndex: 0,
        totalChunks: 1,
        offsetLines: 0,
        offsetBytes: 0,
        lineCount: 4,
        byteSize: 120,
      },
    ];
    const multiHunkSmallLines: DiffLine[] = [
      ...makeDiffLines('hunk-0', 4, 1),
      ...makeDiffLines('hunk-1', 4, 40),
    ];

    const partialMultiHunkSlices: DiffChunkSlice[] = [
      {
        hunkId: 'hunk-0',
        hunkIndex: 0,
        chunkIndex: 0,
        totalChunks: 1,
        offsetLines: 0,
        offsetBytes: 0,
        lineCount: 10,
        byteSize: 480,
      },
      {
        hunkId: 'hunk-1',
        hunkIndex: 1,
        chunkIndex: 0,
        totalChunks: 1,
        offsetLines: 0,
        offsetBytes: 0,
        lineCount: 10,
        byteSize: 480,
      },
      {
        hunkId: 'hunk-2',
        hunkIndex: 2,
        chunkIndex: 0,
        totalChunks: 1,
        offsetLines: 0,
        offsetBytes: 0,
        lineCount: 10,
        byteSize: 480,
      },
    ];

    const splitSingleHunkSlices: DiffChunkSlice[] = [
      {
        hunkId: 'hunk-0',
        hunkIndex: 0,
        chunkIndex: 0,
        totalChunks: 2,
        offsetLines: 0,
        offsetBytes: 0,
        lineCount: 30,
        byteSize: 1600,
      },
      {
        hunkId: 'hunk-0',
        hunkIndex: 0,
        chunkIndex: 1,
        totalChunks: 2,
        offsetLines: 30,
        offsetBytes: 1600,
        lineCount: 30,
        byteSize: 1600,
      },
    ];

    const controller = createCommitDetailsController({
      detailFetcher: async (req) =>
        makeCommitDetail({
          repoId: req.repoId,
          requestId: req.requestId,
          commitOid,
          selectedParentOid: parentOid,
          parentOids: [parentOid],
          files: [
            makeFileEntry('src/small-two-hunks.ts', { additions: 4, deletions: 0 }),
            makeFileEntry('src/partial-chunk-view.ts', { additions: 15, deletions: 0 }),
            makeFileEntry('src/split-single-hunk.ts', { additions: 30, deletions: 0 }),
          ],
        }),
      diffFetcher: async (req) => {
        if (req.repoPath === 'src/small-two-hunks.ts') {
          return makeCommitDiff({
            repoId: req.repoId,
            repoPath: req.repoPath,
            commitOid,
            parentOid,
            requestId: req.requestId,
            hunkCount: 2,
            totalChunks: 2,
            totalLines: 8,
            totalBytes: 240,
            lines: multiHunkSmallLines,
            chunks: multiHunkSmallSlices,
          });
        }
        if (req.repoPath === 'src/partial-chunk-view.ts') {
          return makeCommitDiff({
            repoId: req.repoId,
            repoPath: req.repoPath,
            commitOid,
            parentOid,
            requestId: req.requestId,
            hunkCount: 3,
            chunkIndex: 0,
            totalChunks: 3,
            totalLines: 30,
            totalBytes: 1440,
            lines: makeDiffLines('hunk-0', 10, 1),
            chunks: partialMultiHunkSlices,
          });
        }
        return makeCommitDiff({
          repoId: req.repoId,
          repoPath: req.repoPath,
          commitOid,
          parentOid,
          requestId: req.requestId,
          hunkCount: 1,
          chunkIndex: 0,
          totalChunks: 2,
          totalLines: 60,
          totalBytes: 3200,
          lines: makeDiffLines('hunk-0', 60, 1),
          chunks: splitSingleHunkSlices,
        });
      },
    });

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const root = host.createHostRoot();
    let mounted: Record<string, unknown> | null = null;

    try {
      const ClientCommitDetails = await compileClientSvelteComponent<Record<string, unknown>>(
        'src/components/commit-list/CommitDetails.svelte',
        host.renderer,
      );
      mounted = mount(ClientCommitDetails, {
        target: root,
        renderer: host.renderer,
        props: {
          controller,
          repoId: 'repo-ui4-p1-1',
          commitOid,
        },
      });
      await flushAsyncTicks();

      const rows = host.findAllByTestId(root, 'commit-file-row');

      // 1. 多 Hunk 小文本：不触发大 Diff 保护、无“分片大差异”标签且默认直接渲染两处 Hunk 代码行
      expect(host.findByTestId(root, 'commit-large-diff-summary')).toBeNull();
      expect(rows[0].getAttribute('data-file-kind-hint')).toBe('');
      expect(host.getTextContent(rows[0])).not.toContain('分片大差异');
      expect(host.findAllByTestId(root, 'diff-line-row')).toHaveLength(8);
      expect(host.getTextContent(root)).toContain('hunk_0_row_0');
      expect(host.getTextContent(root)).toContain('hunk_1_row_0');

      // 2. 未全量加载单分片响应：默认折叠保护，指标准确显示“已展开 1/3 分片”且支持按需展开
      host.dispatchEvent(rows[1], 'click');
      await flushAsyncTicks();
      expect(rows[1].getAttribute('data-file-kind-hint')).toBe('large');
      const partialSummary = host.findByTestId(root, 'commit-large-diff-summary')!;
      expect(partialSummary.getAttribute('data-large-diff-mode')).toBe('folded_preview');
      expect(host.getTextContent(host.findByTestId(root, 'commit-large-diff-metrics')!)).toContain(
        '已展开 1/3 分片',
      );
      expect(host.findAllByTestId(root, 'diff-line-row')).toHaveLength(0);

      host.dispatchEvent(host.findByTestId(root, 'commit-large-diff-expand-btn')!, 'click');
      flushSync();
      expect(host.findAllByTestId(root, 'diff-line-row')).toHaveLength(10);

      // 3. 单 Hunk 拆分为多片（slice.totalChunks > 1）：默认折叠保护并支持按需展开
      host.dispatchEvent(rows[2], 'click');
      await flushAsyncTicks();
      expect(rows[2].getAttribute('data-file-kind-hint')).toBe('large');
      const splitSummary = host.findByTestId(root, 'commit-large-diff-summary')!;
      expect(splitSummary.getAttribute('data-large-diff-mode')).toBe('folded_preview');
      expect(host.getTextContent(host.findByTestId(root, 'commit-large-diff-metrics')!)).toContain(
        '2 分片',
      );
      expect(host.findAllByTestId(root, 'diff-line-row')).toHaveLength(0);

      host.dispatchEvent(host.findByTestId(root, 'commit-large-diff-expand-btn')!, 'click');
      flushSync();
      expect(host.findAllByTestId(root, 'diff-line-row').length).toBeGreaterThan(0);
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      controller.dispose();
      restoreGlobals();
    }
  });

  it('7. [P1-2] 图片文件收起释放预览句柄后，经全部入口重新展开均重新签发有效句柄并渲染 <img>，绝不复用死句柄', async () => {
    const commitOid = makeOid(470);
    const parentOid = makeOid(469);
    const pngOld = makeValidPng(6, 4, [0x25, 0x63, 0xeb, 0xff]);
    const pngNew = makeValidPng(10, 8, [0x16, 0xa3, 0x4a, 0xff]);

    const blobRegistry = new Map<string, Blob>();
    let blobSeq = 0;
    vi.spyOn(URL, 'createObjectURL').mockImplementation((obj: Blob | MediaSource) => {
      blobSeq += 1;
      const url = `blob:ui4-img/${blobSeq}`;
      if (obj instanceof Blob) {
        blobRegistry.set(url, obj);
      }
      return url;
    });
    vi.spyOn(URL, 'revokeObjectURL').mockImplementation(() => undefined);

    const activeHandles = new Set<string>();
    const resolvedHandleHistory: string[] = [];
    const releasedHandleHistory: string[] = [];
    let imageIssueSeq = 0;

    const controller = createCommitDetailsController({
      detailFetcher: async (req) =>
        makeCommitDetail({
          repoId: req.repoId,
          requestId: req.requestId,
          commitOid,
          selectedParentOid: parentOid,
          parentOids: [parentOid],
          files: [makeFileEntry('assets/avatar.png', { additions: null, deletions: null })],
        }),
      diffFetcher: async (req) => {
        imageIssueSeq += 1;
        const oldHandle = `img-lease-v${imageIssueSeq}-old`;
        const newHandle = `img-lease-v${imageIssueSeq}-new`;
        activeHandles.add(oldHandle);
        activeHandles.add(newHandle);
        return makeCommitDiff({
          repoId: req.repoId,
          repoPath: req.repoPath,
          commitOid,
          parentOid,
          requestId: req.requestId,
          kind: 'Image',
          lines: [],
          totalLines: 0,
          hunkCount: 0,
          imageDiff: {
            oldSide: {
              fingerprint: `fp-img-old-v${imageIssueSeq}`,
              previewHandle: oldHandle,
              width: 6,
              height: 4,
              byteSize: pngOld.byteLength,
              format: 'png',
            },
            newSide: {
              fingerprint: `fp-img-new-v${imageIssueSeq}`,
              previewHandle: newHandle,
              width: 10,
              height: 8,
              byteSize: pngNew.byteLength,
              format: 'png',
            },
          },
        });
      },
      releasePreview: (handle) => {
        activeHandles.delete(handle);
        releasedHandleHistory.push(handle);
      },
    });

    const resolvePreview = async (
      ctx: ImagePreviewRequestContext,
    ): Promise<ResolvePreviewResult | null> => {
      resolvedHandleHistory.push(ctx.previewHandle);
      if (!activeHandles.has(ctx.previewHandle)) {
        throw new Error(`预览句柄已释放或不存在：${ctx.previewHandle}`);
      }
      return {
        bytes: ctx.side === 'old' ? pngOld : pngNew,
        mimeType: 'image/png',
      };
    };

    const host = createInMemorySvelteRenderer({
      onImgDecode: async (imgEl) => {
        const src = imgEl.attributes.get('src') ?? '';
        const blob = blobRegistry.get(src);
        if (!blob) {
          throw new Error(`缺少对应预览 Blob：${src}`);
        }
        const bytes = new Uint8Array(await blob.arrayBuffer());
        return decodeImageDimensionsFromBytes('png', bytes);
      },
    });
    const restoreGlobals = host.installDomGlobals();
    const root = host.createHostRoot();
    let mounted: Record<string, unknown> | null = null;

    const assertRenderedImagesReady = async (): Promise<void> => {
      await flushAsyncTicks();
      await host.waitForImageLoads();
      await flushAsyncTicks();
      const oldImg = host.findByTestId(root, 'image-diff-img-old');
      const newImg = host.findByTestId(root, 'image-diff-img-new');
      expect(oldImg).not.toBeNull();
      expect(newImg).not.toBeNull();
      expect(oldImg!.naturalWidth).toBe(6);
      expect(oldImg!.naturalHeight).toBe(4);
      expect(newImg!.naturalWidth).toBe(10);
      expect(newImg!.naturalHeight).toBe(8);
      expect(host.findByTestId(root, 'image-diff-side-error-old')).toBeNull();
      expect(host.findByTestId(root, 'image-diff-side-error-new')).toBeNull();
    };

    try {
      const ClientCommitDetails = await compileClientSvelteComponent<Record<string, unknown>>(
        'src/components/commit-list/CommitDetails.svelte',
        host.renderer,
      );
      const ClientImageDiff = await compileClientSvelteComponent<Record<string, unknown>>(
        'src/components/diff-viewer/ImageDiff.svelte',
        host.renderer,
      );
      // 对齐生产 HistoryWorkspacePane.svelte，通过 imageSlot 挂载真实编译的 ImageDiff.svelte
      const imageSlot = Object.assign(
        (anchor: unknown, getImageDiff: () => DiffResponse) => {
          Reflect.apply(ClientImageDiff, undefined, [
            anchor,
            {
              get diff() {
                return getImageDiff();
              },
              resolvePreview,
              releasePreview: (handle: string, ctx?: { repoId?: string }) =>
                controller.releasePreviewHandle(handle, ctx),
            },
          ]);
        },
        { __renderer: host.renderer },
      );
      mounted = mount(ClientCommitDetails, {
        target: root,
        renderer: host.renderer,
        props: {
          controller,
          repoId: 'repo-ui4-img-reexpand',
          commitOid,
          resolvePreview,
          imageSlot,
        },
      });

      // 1. 首次展开：签发 v1 句柄并成功解码渲染双侧 <img>
      await assertRenderedImagesReady();
      expect(imageIssueSeq).toBe(1);
      expect(resolvedHandleHistory).toEqual(['img-lease-v1-old', 'img-lease-v1-new']);

      // 2. 点击文件行收起 -> 释放 v1 句柄；点击「展开查看差异」重展开 -> 签发 v2 句柄并成功渲染 <img>
      const fileRow = host.findByTestId(root, 'commit-file-row')!;
      host.dispatchEvent(fileRow, 'click');
      await flushAsyncTicks();
      expect(host.findByTestId(root, 'commit-diff-collapsed')).not.toBeNull();
      expect(releasedHandleHistory).toEqual(['img-lease-v1-old', 'img-lease-v1-new']);
      expect(activeHandles.size).toBe(0);

      host.dispatchEvent(host.findByTestId(root, 'commit-file-expand-diff-btn')!, 'click');
      await assertRenderedImagesReady();
      expect(imageIssueSeq).toBe(2);
      expect(resolvedHandleHistory).toEqual([
        'img-lease-v1-old',
        'img-lease-v1-new',
        'img-lease-v2-old',
        'img-lease-v2-new',
      ]);

      // 3. 点击标题栏「收起差异」/「展开差异」切换 -> 释放 v2 并签发 v3
      const headerToggleBtn = host.findByTestId(root, 'commit-files-toggle-diff-btn')!;
      host.dispatchEvent(headerToggleBtn, 'click');
      await flushAsyncTicks();
      expect(activeHandles.size).toBe(0);

      host.dispatchEvent(headerToggleBtn, 'click');
      await assertRenderedImagesReady();
      expect(imageIssueSeq).toBe(3);

      // 4. 键盘 Enter 收起 + Space 再展开 -> 释放 v3 并签发 v4
      const filesList = host.findByTestId(root, 'commit-files-list')!;
      host.dispatchEvent(filesList, 'keydown', { key: 'Enter' });
      await flushAsyncTicks();
      expect(activeHandles.size).toBe(0);

      host.dispatchEvent(filesList, 'keydown', { key: ' ' });
      await assertRenderedImagesReady();
      expect(imageIssueSeq).toBe(4);

      // 5. 再次点击文件行收起 + 点击文件行直接重展开 -> 释放 v4 并签发 v5
      host.dispatchEvent(fileRow, 'click');
      await flushAsyncTicks();
      expect(activeHandles.size).toBe(0);

      host.dispatchEvent(fileRow, 'click');
      await assertRenderedImagesReady();
      expect(imageIssueSeq).toBe(5);

      // 整个周期中从未重复解析任何已释放旧句柄
      expect(new Set(resolvedHandleHistory).size).toBe(resolvedHandleHistory.length);
      expect(resolvedHandleHistory).toHaveLength(10);

      // 6. 外部受控 diff !== undefined 场景：收起后再展开不触发控制器重拉，完整保留外部传入图片 Diff
      await unmount(mounted);
      mounted = null;

      const controlledHandleOld = 'controlled-img-old';
      const controlledHandleNew = 'controlled-img-new';
      activeHandles.add(controlledHandleOld);
      activeHandles.add(controlledHandleNew);
      const controlledImageDiff = makeCommitDiff({
        repoId: 'repo-ui4-img-controlled',
        repoPath: 'assets/avatar.png',
        commitOid,
        parentOid,
        kind: 'Image',
        lines: [],
        totalLines: 0,
        hunkCount: 0,
        imageDiff: {
          oldSide: {
            fingerprint: 'fp-ctrl-old',
            previewHandle: controlledHandleOld,
            width: 6,
            height: 4,
            byteSize: pngOld.byteLength,
            format: 'png',
          },
          newSide: {
            fingerprint: 'fp-ctrl-new',
            previewHandle: controlledHandleNew,
            width: 10,
            height: 8,
            byteSize: pngNew.byteLength,
            format: 'png',
          },
        },
      });
      const issueSeqBeforeControlled = imageIssueSeq;
      mounted = mount(ClientCommitDetails, {
        target: root,
        renderer: host.renderer,
        props: {
          detail: makeCommitDetail({
            repoId: 'repo-ui4-img-controlled',
            commitOid,
            selectedParentOid: parentOid,
            parentOids: [parentOid],
            files: [makeFileEntry('assets/avatar.png', { additions: null, deletions: null })],
          }),
          diff: controlledImageDiff,
          resolvePreview,
          releasePreview: () => undefined,
          imageSlot: Object.assign(
            (anchor: unknown, getImageDiff: () => DiffResponse) => {
              Reflect.apply(ClientImageDiff, undefined, [
                anchor,
                {
                  get diff() {
                    return getImageDiff();
                  },
                  resolvePreview,
                  releasePreview: () => undefined,
                },
              ]);
            },
            { __renderer: host.renderer },
          ),
        },
      });
      await assertRenderedImagesReady();
      host.dispatchEvent(host.findByTestId(root, 'commit-file-row')!, 'click');
      await flushAsyncTicks();
      expect(host.findByTestId(root, 'commit-diff-collapsed')).not.toBeNull();
      host.dispatchEvent(host.findByTestId(root, 'commit-file-expand-diff-btn')!, 'click');
      await assertRenderedImagesReady();
      expect(imageIssueSeq).toBe(issueSeqBeforeControlled);
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      controller.dispose();
      restoreGlobals();
    }
  });

  it('8. [P2-1] 文件列表选项 tabindex="-1"、点击/键盘焦点始终留在 listbox 且方向键触发 scrollIntoView({ block: "nearest" })', async () => {
    const commitOid = makeOid(480);
    const parentOid = makeOid(479);

    const controller = createCommitDetailsController({
      detailFetcher: async (req) =>
        makeCommitDetail({
          repoId: req.repoId,
          requestId: req.requestId,
          commitOid,
          selectedParentOid: parentOid,
          parentOids: [parentOid],
          files: [
            makeFileEntry('src/alpha.ts'),
            makeFileEntry('src/beta.ts'),
            makeFileEntry('src/gamma.ts'),
            makeFileEntry('src/delta.ts'),
          ],
        }),
      diffFetcher: async (req) =>
        makeCommitDiff({
          repoId: req.repoId,
          repoPath: req.repoPath,
          commitOid,
          parentOid,
          requestId: req.requestId,
        }),
    });

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const root = host.createHostRoot();
    let mounted: Record<string, unknown> | null = null;

    try {
      const ClientCommitDetails = await compileClientSvelteComponent<Record<string, unknown>>(
        'src/components/commit-list/CommitDetails.svelte',
        host.renderer,
      );
      mounted = mount(ClientCommitDetails, {
        target: root,
        renderer: host.renderer,
        props: {
          controller,
          repoId: 'repo-ui4-focus',
          commitOid,
        },
      });
      await flushAsyncTicks();

      const filesList = host.findByTestId(root, 'commit-files-list')!;
      const rows = host.findAllByTestId(root, 'commit-file-row');
      expect(filesList.getAttribute('role')).toBe('listbox');
      expect(filesList.getAttribute('tabindex')).toBe('0');
      expect(rows).toHaveLength(4);

      // 1. 每个 option 按钮均设 tabindex="-1"
      for (const row of rows) {
        expect(row.getAttribute('role')).toBe('option');
        expect(row.getAttribute('tabindex')).toBe('-1');
      }

      // 2. 点击选项行（含 mousedown 与 click）后焦点保持在 listbox 容器，不分裂到子按钮
      const mousedownPrevented = vi.fn();
      host.dispatchEvent(rows[1], 'mousedown', { preventDefault: mousedownPrevented });
      expect(mousedownPrevented).toHaveBeenCalledTimes(1);
      expect(document.activeElement).toBe(filesList);

      host.dispatchEvent(rows[1], 'click');
      await flushAsyncTicks();
      expect(document.activeElement).toBe(filesList);
      expect(filesList.getAttribute('aria-activedescendant')).toBe('commit-file-option-1');

      // 3. 为每个选项节点挂载 scrollIntoView 间谍，验证 ArrowDown / End / ArrowUp / Home 均滚动目标行至最近可见位置
      const scrollSpies = rows.map((row) => {
        const spy = vi.fn();
        Object.defineProperty(row, 'scrollIntoView', {
          configurable: true,
          writable: true,
          value: spy,
        });
        return spy;
      });

      host.dispatchEvent(filesList, 'keydown', { key: 'ArrowDown' });
      await flushAsyncTicks();
      expect(document.activeElement).toBe(filesList);
      expect(filesList.getAttribute('aria-activedescendant')).toBe('commit-file-option-2');
      expect(scrollSpies[2]).toHaveBeenCalledWith({ block: 'nearest' });

      host.dispatchEvent(filesList, 'keydown', { key: 'End' });
      await flushAsyncTicks();
      expect(document.activeElement).toBe(filesList);
      expect(filesList.getAttribute('aria-activedescendant')).toBe('commit-file-option-3');
      expect(scrollSpies[3]).toHaveBeenCalledWith({ block: 'nearest' });

      host.dispatchEvent(filesList, 'keydown', { key: 'ArrowUp' });
      await flushAsyncTicks();
      expect(document.activeElement).toBe(filesList);
      expect(filesList.getAttribute('aria-activedescendant')).toBe('commit-file-option-2');
      expect(scrollSpies[2]).toHaveBeenCalledTimes(2);

      host.dispatchEvent(filesList, 'keydown', { key: 'Home' });
      await flushAsyncTicks();
      expect(document.activeElement).toBe(filesList);
      expect(filesList.getAttribute('aria-activedescendant')).toBe('commit-file-option-0');
      expect(scrollSpies[0]).toHaveBeenCalledWith({ block: 'nearest' });
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      controller.dispose();
      restoreGlobals();
    }
  });

  it('9. [P2-2 & P2-3] SHA 复制 copySeq 防护拦截 A→B→A 快速切回与连点乱序回填，且缺失剪贴板接口走中文错误回退', async () => {
    const commitA = makeOid(490);
    const commitB = makeOid(491);
    const pendingCopies: Array<{ sha: string; deferred: Deferred<void> }> = [];
    const onCopyShaSpy = vi.fn();

    const controller = createCommitDetailsController({
      detailFetcher: async (req) =>
        makeCommitDetail({
          repoId: req.repoId,
          requestId: req.requestId,
          commitOid: req.commitOid,
          subject: req.commitOid === commitA ? 'commit A' : 'commit B',
          files: [],
        }),
    });

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const root = host.createHostRoot();
    let mounted: Record<string, unknown> | null = null;

    try {
      const ClientCommitDetails = await compileClientSvelteComponent<Record<string, unknown>>(
        'src/components/commit-list/CommitDetails.svelte',
        host.renderer,
      );
      mounted = mount(ClientCommitDetails, {
        target: root,
        renderer: host.renderer,
        props: {
          controller,
          repoId: 'repo-ui4-copy-race',
          commitOid: commitA,
          copyText: (sha: string) => {
            const deferred = createDeferred<void>();
            pendingCopies.push({ sha, deferred });
            return deferred.promise;
          },
          onCopySha: onCopyShaSpy,
        },
      });
      await flushAsyncTicks();

      // 1. A -> B -> A 快速切回：第一次在 A 发起的在途复制已在切换时作废，切回 A 后返回绝不回填
      const copyBtnA = host.findByTestId(root, 'commit-copy-sha-btn')!;
      host.dispatchEvent(copyBtnA, 'click');
      expect(pendingCopies).toHaveLength(1);

      await controller.setCommit({ repoId: 'repo-ui4-copy-race', commitOid: commitB });
      await flushAsyncTicks();
      await controller.setCommit({ repoId: 'repo-ui4-copy-race', commitOid: commitA });
      await flushAsyncTicks();

      pendingCopies[0].deferred.resolve(undefined);
      await flushAsyncTicks();
      expect(host.findByTestId(root, 'commit-copy-sha-btn')!.getAttribute('data-copy-state')).toBe(
        'idle',
      );
      expect(host.getTextContent(host.findByTestId(root, 'commit-copy-sha-status')!).trim()).toBe(
        '',
      );
      expect(onCopyShaSpy).not.toHaveBeenCalled();

      // 2. 连点竞态（第一次慢失败，第二次快成功）：旧失败返回绝不覆盖最新“已复制”状态
      const copyBtn = host.findByTestId(root, 'commit-copy-sha-btn')!;
      host.dispatchEvent(copyBtn, 'click');
      host.dispatchEvent(copyBtn, 'click');
      expect(pendingCopies).toHaveLength(3);

      pendingCopies[2].deferred.resolve(undefined);
      await flushAsyncTicks();
      expect(copyBtn.getAttribute('data-copy-state')).toBe('copied');
      expect(onCopyShaSpy).toHaveBeenCalledTimes(1);

      pendingCopies[1].deferred.reject(new Error('旧复制请求超时'));
      await flushAsyncTicks();
      expect(copyBtn.getAttribute('data-copy-state')).toBe('copied');
      expect(host.getTextContent(host.findByTestId(root, 'commit-copy-sha-status')!)).toContain(
        commitA.slice(0, 7),
      );

      // 2b. 反向连点竞态（第一次慢成功，第二次快失败）：旧成功返回绝不覆盖最新失败态，也不多触发 onCopySha
      host.dispatchEvent(copyBtn, 'click');
      host.dispatchEvent(copyBtn, 'click');
      expect(pendingCopies).toHaveLength(5);

      pendingCopies[4].deferred.reject(new Error('剪贴板写入失败'));
      await flushAsyncTicks();
      expect(copyBtn.getAttribute('data-copy-state')).toBe('failed');

      pendingCopies[3].deferred.resolve(undefined);
      await flushAsyncTicks();
      expect(copyBtn.getAttribute('data-copy-state')).toBe('failed');
      expect(onCopyShaSpy).toHaveBeenCalledTimes(1);

      // 3. 未提供 copyText 且无 navigator.clipboard 时优雅降级为失败回退态（对应中文报错路径）
      await unmount(mounted);
      mounted = null;

      mounted = mount(ClientCommitDetails, {
        target: root,
        renderer: host.renderer,
        props: {
          detail: makeCommitDetail({ commitOid: commitA, files: [] }),
        },
      });
      flushSync();
      const fallbackCopyBtn = host.findByTestId(root, 'commit-copy-sha-btn')!;
      host.dispatchEvent(fallbackCopyBtn, 'click');
      await flushAsyncTicks();
      expect(fallbackCopyBtn.getAttribute('data-copy-state')).toBe('failed');
      expect(host.getTextContent(host.findByTestId(root, 'commit-copy-sha-status')!)).toContain(
        '手动选中',
      );
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      controller.dispose();
      restoreGlobals();
    }
  });
});
