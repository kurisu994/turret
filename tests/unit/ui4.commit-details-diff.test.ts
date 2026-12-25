// UI-4（提交详情与 Diff）专项单元测试
//
// 覆盖：
// 1. 身份分层（作者/同提交者/异提交者）、长正文折叠判定与无外发邮箱头像模型；
// 2. SHA 复制反馈状态机与切换提交零残留重置；
// 3. 父节点模式（0/1/多父）解析、切换同步文件列表（含原文件消失与空文件集重置）与外部 parentOid 游标重置；
// 4. 严格竞态防抢占（快速切提交、切合并提交父节点、切文件、分片展开竞态、详情未落定拦截、迟到图片预览句柄释放）；
// 5. 变更文件按需展开/收起状态机与完整键盘动作（ArrowUp/Down、Home/End、Enter、Space）；
// 6. 大 Diff 摘要评估与按需展开保护（folded_preview 与 chunked_summary 双形态）；
// 7. 图片、纯权限、重命名、复合元数据与二进制差异辅助逻辑；
// 8. UI-4 样式静态红线与 src/app.css 深浅主题 / 900px 窄窗 Token 1:1 对称性自检。

import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { describe, expect, it } from 'vitest';
import type { DiffChunkSlice, DiffLine, DiffRequest, DiffResponse } from '$lib/ipc';
import type {
  CommitDetailRequest,
  CommitDetailResponse,
  CommitFileEntry,
} from '$lib/ipc_m11';
import { buildAuthorAvatarModel } from '../../src/components/commit-list/commit-author-avatar';
import { createCommitDetailsController } from '../../src/components/commit-list/commit-details-controller';
import {
  formatCommitDiffStats,
  getCommitFileStatusBadge,
  getCommitParentMode,
  resolveCommitParents,
} from '../../src/components/commit-list/commit-details-format';
import {
  createCommitDetailsPropSyncState,
  syncCommitDetailsTargetProps,
} from '../../src/components/commit-list/commit-details-sync';
import {
  COMMIT_BODY_COLLAPSE_CHAR_THRESHOLD,
  COMMIT_BODY_COLLAPSE_LINE_THRESHOLD,
  createCopiedShaFeedback,
  createFailedShaCopyFeedback,
  createIdleShaCopyFeedback,
  hasDistinctCommitCommitter,
  resolveCommitFileKindHint,
  resolveCommitFileListKeyAction,
  resolveVisibleShaCopyFeedback,
  shouldCollapseCommitBody,
  transitionCommitFileExpandOnClick,
  transitionCommitFileExpandOnKeyAction,
  type CommitFileExpandState,
} from '../../src/components/commit-list/commit-details-view-model';
import {
  LARGE_DIFF_BYTE_THRESHOLD,
  LARGE_DIFF_LINE_THRESHOLD,
  buildDiffHeaderMeta,
  buildLargeDiffIdentityKey,
  describeGitFileMode,
  evaluateLargeDiffSummary,
  isCompoundPureMetadataDiff,
  isPureMetadataDiff,
} from '../../src/components/diff-viewer/diffViewerModel';

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const REPO_ROOT = path.resolve(__dirname, '../..');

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

async function flushMicrotasks(rounds = 8): Promise<void> {
  for (let i = 0; i < rounds; i += 1) {
    await Promise.resolve();
  }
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
    additions: overrides.additions !== undefined ? overrides.additions : 5,
    deletions: overrides.deletions !== undefined ? overrides.deletions : 2,
  };
}

function makeCommitDetail(
  overrides: Partial<CommitDetailResponse> = {},
): CommitDetailResponse {
  const commitOid = overrides.commitOid ?? makeOid(10);
  const parentOid = makeOid(9);
  const parentOids = overrides.parentOids ?? [parentOid];
  return {
    repoId: overrides.repoId ?? 'repo-ui4',
    requestId: overrides.requestId ?? 'req-detail-1',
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
        subject: `parent #${idx + 1}`,
      })),
    subject: overrides.subject ?? 'feat(ui4): 提交详情与 Diff 分层重排',
    body: overrides.body ?? '保留完整提交说明并去掉多余嵌套边框。',
    authorName: overrides.authorName ?? 'Alice Dev',
    authorEmail: overrides.authorEmail ?? 'alice@turret.local',
    authorTimestampSec: overrides.authorTimestampSec ?? 1_735_100_000,
    committerName: overrides.committerName ?? 'Alice Dev',
    committerEmail: overrides.committerEmail ?? 'alice@turret.local',
    committerTimestampSec: overrides.committerTimestampSec ?? 1_735_100_000,
    refBadges: overrides.refBadges ?? ['HEAD -> main'],
    files: overrides.files ?? [makeFileEntry('src/main.ts')],
  };
}

function makeCommitDiff(overrides: Partial<DiffResponse> = {}): DiffResponse {
  const repoPath = overrides.repoPath ?? 'src/main.ts';
  const lines = overrides.lines ?? [
    {
      kind: 'Context',
      hunkId: 'hunk-0',
      oldLineNumber: 1,
      newLineNumber: 1,
      content: 'export const version = 1;',
    },
  ];
  return {
    repoId: overrides.repoId ?? 'repo-ui4',
    repoPath,
    displayPath: overrides.displayPath ?? repoPath,
    basis: overrides.basis ?? 'Commit',
    kind: overrides.kind ?? 'Text',
    stateVersion: overrides.stateVersion ?? 1,
    indexVersion: overrides.indexVersion ?? 1,
    requestId: overrides.requestId ?? 'req-diff-1',
    ignoreWhitespace: overrides.ignoreWhitespace ?? false,
    sourceFingerprint: overrides.sourceFingerprint ?? `fp-${repoPath}`,
    commitOid: overrides.commitOid ?? makeOid(10),
    parentOid: overrides.parentOid !== undefined ? overrides.parentOid : makeOid(9),
    totalLines: overrides.totalLines ?? lines.length,
    totalBytes: overrides.totalBytes ?? 160,
    maxLineChars: overrides.maxLineChars ?? 42,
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

function makeTextDiffLines(hunkId: string, count: number, startLine = 1): DiffLine[] {
  return Array.from({ length: count }, (_, idx) => ({
    kind: idx % 2 === 0 ? 'Context' : 'Addition',
    hunkId,
    oldLineNumber: idx % 2 === 0 ? startLine + idx : null,
    newLineNumber: startLine + idx,
    content: `const ${hunkId.replace('-', '_')}_line_${idx} = ${idx};`,
  }));
}

function makeImageCommitDiff(
  handlePrefix: string,
  overrides: Partial<DiffResponse> = {},
): DiffResponse {
  return makeCommitDiff({
    repoPath: overrides.repoPath ?? 'assets/logo.png',
    displayPath: overrides.displayPath ?? 'assets/logo.png',
    kind: 'Image',
    lines: [],
    hunkCount: 0,
    imageDiff: {
      oldSide: {
        fingerprint: `${handlePrefix}-fp-old`,
        previewHandle: `${handlePrefix}-old`,
        width: 120,
        height: 80,
        byteSize: 2048,
        format: 'png',
      },
      newSide: {
        fingerprint: `${handlePrefix}-fp-new`,
        previewHandle: `${handlePrefix}-new`,
        width: 160,
        height: 100,
        byteSize: 3072,
        format: 'png',
      },
    },
    ...overrides,
  });
}

describe('UI-4 · 身份分层、SHA 复制状态重置与长说明折叠判定', () => {
  it('精确识别同提交者与异提交者（姓名/邮箱/时间任一不同均独立分层），且头像占位仅消费姓名不泄露邮箱', () => {
    expect(hasDistinctCommitCommitter(null)).toBe(false);

    const samePerson = makeCommitDetail();
    expect(hasDistinctCommitCommitter(samePerson)).toBe(false);

    const diffName = makeCommitDetail({ committerName: 'Bob Maintainer' });
    expect(hasDistinctCommitCommitter(diffName)).toBe(true);

    const diffEmail = makeCommitDetail({ committerEmail: 'ci-bot@turret.local' });
    expect(hasDistinctCommitCommitter(diffEmail)).toBe(true);

    const diffTime = makeCommitDetail({
      committerTimestampSec: samePerson.authorTimestampSec + 300,
    });
    expect(hasDistinctCommitCommitter(diffTime)).toBe(true);

    // 复用 UI-3 本地确定性头像：即使输入意外含邮箱也截断域名，绝不外发或暴露邮箱
    const avatar = buildAuthorAvatarModel('风堇');
    expect(avatar.initials).toBe('风堇');
    expect(avatar.isFallback).toBe(false);
    const emailSanitized = buildAuthorAvatarModel('secret-user@private.corp');
    expect(emailSanitized.displayName).toBe('secret-user');
    expect(emailSanitized.displayName).not.toContain('private.corp');
  });

  it('SHA 复制反馈严格绑定当前提交 OID，切换提交或清空时立即归零不残留', () => {
    const shaA = makeOid(101);
    const shaB = makeOid(102);

    const idle = createIdleShaCopyFeedback();
    expect(idle).toEqual({ status: 'idle', sha: null, message: '' });

    const copied = createCopiedShaFeedback(shaA);
    expect(copied.status).toBe('copied');
    expect(copied.message).toContain(shaA.slice(0, 7));

    // 同提交（兼容大写）可见
    expect(resolveVisibleShaCopyFeedback(copied, shaA)).toEqual(copied);
    expect(resolveVisibleShaCopyFeedback(copied, shaA.toUpperCase())).toEqual(copied);

    // 切换到新提交 B 或空提交立即重置为空闲，杜绝旧提交“已复制”残留
    expect(resolveVisibleShaCopyFeedback(copied, shaB)).toEqual(idle);
    expect(resolveVisibleShaCopyFeedback(copied, null)).toEqual(idle);

    // 复制失败回退反馈同样严格绑定原提交
    const failed = createFailedShaCopyFeedback(shaA);
    expect(failed.status).toBe('failed');
    expect(failed.message).toContain('手动选中');
    expect(resolveVisibleShaCopyFeedback(failed, shaA)).toEqual(failed);
    expect(resolveVisibleShaCopyFeedback(failed, shaB)).toEqual(idle);
  });

  it('长提交说明按行数与字符阈值判定折叠，短说明默认完整展开', () => {
    expect(shouldCollapseCommitBody('')).toBe(false);
    expect(shouldCollapseCommitBody(null)).toBe(false);
    expect(shouldCollapseCommitBody('单行补充说明')).toBe(false);

    const sixLines = Array.from({ length: COMMIT_BODY_COLLAPSE_LINE_THRESHOLD }, (_, i) => `L${i}`).join('\n');
    expect(shouldCollapseCommitBody(sixLines)).toBe(false);

    const sevenLines = Array.from(
      { length: COMMIT_BODY_COLLAPSE_LINE_THRESHOLD + 1 },
      (_, i) => `Line ${i}`,
    ).join('\n');
    expect(shouldCollapseCommitBody(sevenLines)).toBe(true);

    const longSingleParagraph = 'A'.repeat(COMMIT_BODY_COLLAPSE_CHAR_THRESHOLD);
    expect(shouldCollapseCommitBody(longSingleParagraph)).toBe(true);
  });
});

describe('UI-4 · 父节点模式（0/1/多父）与切换同步文件集合', () => {
  it('准确识别 0 父根提交、1 父普通提交与 2/3 父合并提交，并在缺少 parents 摘要时按 parentOids 兜底', () => {
    const root = makeCommitDetail({ parentOids: [], parents: [], selectedParentOid: null });
    expect(getCommitParentMode(root)).toBe('root');
    expect(resolveCommitParents(root)).toEqual([]);

    const single = makeCommitDetail({
      parentOids: [makeOid(1)],
      parents: [],
      selectedParentOid: makeOid(1),
    });
    expect(getCommitParentMode(single)).toBe('single');
    expect(resolveCommitParents(single)).toEqual([
      { oid: makeOid(1), shortOid: makeOid(1).slice(0, 7), subject: '' },
    ]);

    const octopus = makeCommitDetail({
      parentOids: [makeOid(1), makeOid(2), makeOid(3)],
      parents: [
        { oid: makeOid(1), shortOid: makeOid(1).slice(0, 7), subject: 'P1 main' },
        { oid: makeOid(2), shortOid: makeOid(2).slice(0, 7), subject: 'P2 feat-a' },
        { oid: makeOid(3), shortOid: makeOid(3).slice(0, 7), subject: 'P3 feat-b' },
      ],
    });
    expect(getCommitParentMode(octopus)).toBe('merge');
    expect(resolveCommitParents(octopus)).toHaveLength(3);
  });

  it('切换合并提交父节点同步更新文件集合与 Diff：原文件不存在时自动切换，无变更时彻底清空不残留', async () => {
    const mergeOid = makeOid(200);
    const p1 = makeOid(191);
    const p2 = makeOid(192);
    const p3 = makeOid(193);

    const controller = createCommitDetailsController({
      detailFetcher: async (req) => {
        const chosen = req.parentOid ?? p1;
        if (chosen === p1) {
          return makeCommitDetail({
            repoId: req.repoId,
            requestId: req.requestId,
            commitOid: mergeOid,
            selectedParentOid: p1,
            parentOids: [p1, p2, p3],
            files: [
              makeFileEntry('src/only-p1.ts'),
              makeFileEntry('src/shared.ts'),
            ],
          });
        }
        if (chosen === p2) {
          return makeCommitDetail({
            repoId: req.repoId,
            requestId: req.requestId,
            commitOid: mergeOid,
            selectedParentOid: p2,
            parentOids: [p1, p2, p3],
            files: [
              makeFileEntry('src/only-p2.ts', { status: 'Added' }),
              makeFileEntry('src/shared.ts'),
            ],
          });
        }
        return makeCommitDetail({
          repoId: req.repoId,
          requestId: req.requestId,
          commitOid: mergeOid,
          selectedParentOid: p3,
          parentOids: [p1, p2, p3],
          files: [],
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

    await controller.setCommit({ repoId: 'repo-ui4', commitOid: mergeOid });
    await flushMicrotasks();
    expect(controller.getState().selectedParentOid).toBe(p1);
    expect(controller.getState().selectedFilePath).toBe('src/only-p1.ts');
    expect(controller.getState().activeDiff?.parentOid).toBe(p1);

    // 1. P1 选中 only-p1.ts，切到 P2 后该文件不存在 -> 自动切至 P2 首文件 only-p2.ts 并重拉 Diff
    await controller.selectParent(p2);
    await flushMicrotasks();
    expect(controller.getState().selectedParentOid).toBe(p2);
    expect(controller.getState().selectedFilePath).toBe('src/only-p2.ts');
    expect(controller.getState().activeDiff?.repoPath).toBe('src/only-p2.ts');
    expect(controller.getState().activeDiff?.parentOid).toBe(p2);

    // 2. P2 选中双父共有文件 src/shared.ts，切回 P1 后保留同路径但以 P1 基准刷新 Diff
    await controller.selectFile('src/shared.ts');
    await flushMicrotasks();
    expect(controller.getState().activeDiff?.repoPath).toBe('src/shared.ts');
    expect(controller.getState().activeDiff?.parentOid).toBe(p2);

    await controller.selectParent(p1);
    await flushMicrotasks();
    expect(controller.getState().selectedParentOid).toBe(p1);
    expect(controller.getState().selectedFilePath).toBe('src/shared.ts');
    expect(controller.getState().activeDiff?.repoPath).toBe('src/shared.ts');
    expect(controller.getState().activeDiff?.parentOid).toBe(p1);

    // 3. 切到无文件变更的 P3 -> 彻底清空 selectedFilePath 与 activeDiff，不残留 P1 的 Diff
    await controller.selectParent(p3);
    await flushMicrotasks();
    expect(controller.getState().selectedParentOid).toBe(p3);
    expect(controller.getState().selectedFilePath).toBeNull();
    expect(controller.getState().activeDiff).toBeNull();

    controller.dispose();
  });

  it('切到其他提交再切回原提交时，syncCommitDetailsTargetProps 重置 parentOid 游标不遗漏显式父节点', async () => {
    const cA = makeOid(210);
    const cB = makeOid(211);
    const p2 = makeOid(202);
    const requestedParents: Array<{ commitOid: string; parentOid: string | null }> = [];

    const controller = createCommitDetailsController({
      detailFetcher: async (req) => {
        requestedParents.push({ commitOid: req.commitOid, parentOid: req.parentOid });
        return makeCommitDetail({
          repoId: req.repoId,
          requestId: req.requestId,
          commitOid: req.commitOid,
          selectedParentOid: req.parentOid ?? makeOid(201),
          parentOids: [makeOid(201), p2],
          files: [],
        });
      },
    });
    const syncState = createCommitDetailsPropSyncState();

    syncCommitDetailsTargetProps({
      current: controller,
      state: syncState,
      hasRepoOrCommitProp: true,
      rawRepoId: 'repo-sync',
      rawCommitOid: cA,
      nextParentProp: p2,
      currentStateVer: 1,
      currentIndexVer: 1,
    });
    await flushMicrotasks();

    syncCommitDetailsTargetProps({
      current: controller,
      state: syncState,
      hasRepoOrCommitProp: true,
      rawRepoId: 'repo-sync',
      rawCommitOid: cB,
      nextParentProp: undefined,
      currentStateVer: 1,
      currentIndexVer: 1,
    });
    await flushMicrotasks();

    // 切回 cA 并再次传入同一个 p2 -> 必须再次携带 parentOid: p2 而非因旧游标跳过
    syncCommitDetailsTargetProps({
      current: controller,
      state: syncState,
      hasRepoOrCommitProp: true,
      rawRepoId: 'repo-sync',
      rawCommitOid: cA,
      nextParentProp: p2,
      currentStateVer: 1,
      currentIndexVer: 1,
    });
    await flushMicrotasks();

    expect(requestedParents).toEqual([
      { commitOid: cA, parentOid: p2 },
      { commitOid: cB, parentOid: null },
      { commitOid: cA, parentOid: p2 },
    ]);
    controller.dispose();
  });
});

describe('UI-4 · 竞态防抢占（切提交 / 切父节点 / 切文件 / 分片展开 / 迟到图片句柄释放）', () => {
  it('快速切文件（A -> B -> C）时，迟到的旧文件图片 Diff 绝不覆盖最新文件且立即释放双侧图片预览句柄', async () => {
    const commitOid = makeOid(300);
    const parentOid = makeOid(299);
    const diffDeferreds = new Map<string, Deferred<DiffResponse>>();
    const diffReqs = new Map<string, DiffRequest>();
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
            makeFileEntry('assets/a.png', { additions: null, deletions: null }),
            makeFileEntry('assets/b.png', { additions: null, deletions: null }),
            makeFileEntry('src/c.ts'),
          ],
        }),
      diffFetcher: (req) => {
        diffReqs.set(req.repoPath, req);
        const deferred = createDeferred<DiffResponse>();
        diffDeferreds.set(req.repoPath, deferred);
        return deferred.promise;
      },
      releasePreview: (handle) => {
        releasedHandles.push(handle);
      },
    });

    await controller.setCommit({ repoId: 'repo-race-files', commitOid });
    await flushMicrotasks();

    // 初始已发出 assets/a.png 请求，尚未返回时迅速连续切至 b.png -> c.ts
    const pB = controller.selectFile('assets/b.png');
    const pC = controller.selectFile('src/c.ts');

    // 最新文件 src/c.ts 先返回
    const reqC = diffReqs.get('src/c.ts')!;
    diffDeferreds.get('src/c.ts')!.resolve(
      makeCommitDiff({
        repoId: 'repo-race-files',
        repoPath: 'src/c.ts',
        commitOid,
        parentOid,
        requestId: reqC.requestId,
      }),
    );
    await pC;
    await flushMicrotasks();

    // 迟到的 a.png 与 b.png 图片 Diff 随后返回 -> 均必须被拒收并立即释放全部预览句柄
    const reqA = diffReqs.get('assets/a.png')!;
    diffDeferreds.get('assets/a.png')!.resolve(
      makeImageCommitDiff('late-a', {
        repoId: 'repo-race-files',
        repoPath: 'assets/a.png',
        commitOid,
        parentOid,
        requestId: reqA.requestId,
      }),
    );
    const reqB = diffReqs.get('assets/b.png')!;
    diffDeferreds.get('assets/b.png')!.resolve(
      makeImageCommitDiff('late-b', {
        repoId: 'repo-race-files',
        repoPath: 'assets/b.png',
        commitOid,
        parentOid,
        requestId: reqB.requestId,
      }),
    );
    await pB;
    await flushMicrotasks();

    expect(controller.getState().selectedFilePath).toBe('src/c.ts');
    expect(controller.getState().activeDiff?.repoPath).toBe('src/c.ts');
    expect(controller.getState().droppedStaleDiffCount).toBe(2);
    expect(controller.getState().lastDroppedDiffReason).toBe('superseded_request');
    expect(releasedHandles).toEqual([
      'late-a-old',
      'late-a-new',
      'late-b-old',
      'late-b-new',
    ]);

    controller.dispose();
  });

  it('合并提交来回切父（P1 -> P2 -> P1）且详情加载中拒绝误发 selectFile 请求，迟到 P2 详情绝不覆盖 P1', async () => {
    const mergeOid = makeOid(310);
    const p1 = makeOid(301);
    const p2 = makeOid(302);
    const detailDeferreds: Array<{ req: CommitDetailRequest; deferred: Deferred<CommitDetailResponse> }> = [];
    const diffCalls: DiffRequest[] = [];

    const controller = createCommitDetailsController({
      detailFetcher: (req) => {
        const deferred = createDeferred<CommitDetailResponse>();
        detailDeferreds.push({ req, deferred });
        return deferred.promise;
      },
      diffFetcher: async (req) => {
        diffCalls.push(req);
        return makeCommitDiff({
          repoId: req.repoId,
          repoPath: req.repoPath,
          requestId: req.requestId,
          commitOid: req.commitOid,
          parentOid: req.parentOid ?? null,
        });
      },
    });

    const pInit = controller.setCommit({ repoId: 'repo-race-parent', commitOid: mergeOid });
    // 详情尚在途中时调用 selectFile 不得发出 parentOid: null 的错配 Diff 请求
    const blockedSelect = await controller.selectFile('src/premature.ts');
    expect(blockedSelect).toBeNull();
    expect(diffCalls).toHaveLength(0);

    // 首次 P1 返回
    const first = detailDeferreds[0];
    first.deferred.resolve(
      makeCommitDetail({
        repoId: 'repo-race-parent',
        requestId: first.req.requestId,
        commitOid: mergeOid,
        selectedParentOid: p1,
        parentOids: [p1, p2],
        files: [makeFileEntry('src/p1-file.ts')],
      }),
    );
    await pInit;
    await flushMicrotasks();

    // 快速切换 P1 -> P2 -> P1
    const pToP2 = controller.selectParent(p2);
    const pBackToP1 = controller.selectParent(p1);

    const reqP2 = detailDeferreds[1];
    const reqP1Again = detailDeferreds[2];

    // 后发的 P1 先返回
    reqP1Again.deferred.resolve(
      makeCommitDetail({
        repoId: 'repo-race-parent',
        requestId: reqP1Again.req.requestId,
        commitOid: mergeOid,
        selectedParentOid: p1,
        parentOids: [p1, p2],
        files: [makeFileEntry('src/p1-file.ts')],
      }),
    );
    await pBackToP1;
    await flushMicrotasks();

    // 迟到的 P2 详情随后到达 -> 必须丢弃且绝不触发 P2 的文件 Diff 请求
    reqP2.deferred.resolve(
      makeCommitDetail({
        repoId: 'repo-race-parent',
        requestId: reqP2.req.requestId,
        commitOid: mergeOid,
        selectedParentOid: p2,
        parentOids: [p1, p2],
        files: [makeFileEntry('src/p2-stale.ts')],
      }),
    );
    await pToP2;
    await flushMicrotasks();

    expect(controller.getState().selectedParentOid).toBe(p1);
    expect(controller.getState().detail?.files.map((f) => f.repoPath)).toEqual(['src/p1-file.ts']);
    expect(controller.getState().droppedStaleDetailCount).toBe(1);
    expect(diffCalls.some((c) => c.repoPath === 'src/p2-stale.ts')).toBe(false);

    controller.dispose();
  });

  it('分片展开在途时切换文件或父节点，迟到分片响应（含图片句柄与异常）一律丢弃不污染新文件', async () => {
    const commitOid = makeOid(320);
    const parentOid = makeOid(319);
    const slice0: DiffChunkSlice = {
      hunkId: 'hunk-0',
      hunkIndex: 0,
      chunkIndex: 0,
      totalChunks: 2,
      offsetLines: 0,
      offsetBytes: 0,
      lineCount: 2,
      byteSize: 60,
    };
    const slice1: DiffChunkSlice = {
      hunkId: 'hunk-0',
      hunkIndex: 0,
      chunkIndex: 1,
      totalChunks: 2,
      offsetLines: 2,
      offsetBytes: 60,
      lineCount: 2,
      byteSize: 60,
    };

    let pendingChunk0: Deferred<DiffResponse> | null = null;
    let pendingChunk0ReqId = '';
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
            makeFileEntry('src/huge.ts', { additions: 600, deletions: 100 }),
            makeFileEntry('src/small.ts', { additions: 2, deletions: 1 }),
          ],
        }),
      diffFetcher: (req) => {
        if (req.repoPath === 'src/huge.ts' && req.hunkIndex === 0 && req.chunkIndex === 0) {
          pendingChunk0ReqId = req.requestId ?? '';
          pendingChunk0 = createDeferred<DiffResponse>();
          return pendingChunk0.promise;
        }
        if (req.repoPath === 'src/huge.ts') {
          return Promise.resolve(
            makeCommitDiff({
              repoId: req.repoId,
              repoPath: 'src/huge.ts',
              commitOid,
              parentOid,
              requestId: req.requestId,
              summaryOnly: true,
              truncatedReasons: ['MaxLines'],
              totalLines: 700,
              totalBytes: 220_000,
              hunkCount: 1,
              totalChunks: 2,
              lines: [],
              chunks: [slice0, slice1],
            }),
          );
        }
        return Promise.resolve(
          makeCommitDiff({
            repoId: req.repoId,
            repoPath: 'src/small.ts',
            commitOid,
            parentOid,
            requestId: req.requestId,
          }),
        );
      },
      releasePreview: (handle) => {
        releasedHandles.push(handle);
      },
    });

    await controller.setCommit({ repoId: 'repo-chunk-race', commitOid });
    await flushMicrotasks();

    // 发起 chunk 0:0 展开请求，未返回前立即切到 src/small.ts
    const pExpand = controller.expandChunk(slice0);
    expect(pendingChunk0).not.toBeNull();
    expect(controller.getState().expandingChunkKeys.has('0:0')).toBe(true);

    await controller.selectFile('src/small.ts');
    await flushMicrotasks();
    expect(controller.getState().activeDiff?.repoPath).toBe('src/small.ts');
    expect(controller.getState().expandingChunkKeys.size).toBe(0);

    // 迟到的旧文件分片响应携带句柄返回 -> 必须丢弃并释放其句柄，绝不覆盖 src/small.ts
    pendingChunk0!.resolve(
      makeImageCommitDiff('stale-chunk-img', {
        repoId: 'repo-chunk-race',
        repoPath: 'src/huge.ts',
        commitOid,
        parentOid,
        requestId: pendingChunk0ReqId,
      }),
    );
    await pExpand;
    await flushMicrotasks();

    expect(controller.getState().activeDiff?.repoPath).toBe('src/small.ts');
    expect(controller.getState().expandedChunks.size).toBe(0);
    expect(controller.getState().chunkErrors.size).toBe(0);
    expect(controller.getState().droppedStaleDiffCount).toBe(1);
    expect(controller.getState().lastDroppedDiffReason).toBe('superseded_request');
    expect(releasedHandles).toEqual(['stale-chunk-img-old', 'stale-chunk-img-new']);

    controller.dispose();
  });
});

describe('UI-4 · 变更文件按需展开状态机、键盘操作与大 Diff 摘要保护', () => {
  it('按需展开/收起状态机支持单击切选展开、再点收起以及完整键盘操作（Arrow/Home/End/Enter/Space）', () => {
    const files: CommitFileEntry[] = [
      makeFileEntry('src/a.ts'),
      makeFileEntry('src/b.ts', { status: 'Renamed', oldPath: 'src/b-old.ts' }),
      makeFileEntry('src/c.ts', { status: 'Deleted' }),
    ];

    // 1. 点击状态转换：已选中再次点击 -> 收起；再点 -> 展开；点击另一文件 -> 选中并展开
    let state: CommitFileExpandState = { selectedFilePath: 'src/a.ts', isExpanded: true };
    state = transitionCommitFileExpandOnClick(state, 'src/a.ts');
    expect(state).toEqual({ selectedFilePath: 'src/a.ts', isExpanded: false });
    state = transitionCommitFileExpandOnClick(state, 'src/a.ts');
    expect(state).toEqual({ selectedFilePath: 'src/a.ts', isExpanded: true });
    state = transitionCommitFileExpandOnClick(state, 'src/b.ts');
    expect(state).toEqual({ selectedFilePath: 'src/b.ts', isExpanded: true });

    const key = (k: string, mods: Partial<KeyboardEvent> = {}) => ({
      key: k,
      metaKey: mods.metaKey ?? false,
      ctrlKey: mods.ctrlKey ?? false,
      altKey: mods.altKey ?? false,
      defaultPrevented: mods.defaultPrevented ?? false,
    });

    // 2. 键盘方向键 / Home / End 选中并展开
    const downAction = resolveCommitFileListKeyAction(files, 'src/a.ts', key('ArrowDown'));
    expect(downAction).toEqual({ type: 'select', file: files[1] });
    state = transitionCommitFileExpandOnKeyAction(
      { selectedFilePath: 'src/a.ts', isExpanded: false },
      downAction,
    );
    expect(state).toEqual({ selectedFilePath: 'src/b.ts', isExpanded: true });

    const endAction = resolveCommitFileListKeyAction(files, 'src/b.ts', key('End'));
    expect(endAction).toEqual({ type: 'select', file: files[2] });
    const homeAction = resolveCommitFileListKeyAction(files, 'src/c.ts', key('Home'));
    expect(homeAction).toEqual({ type: 'select', file: files[0] });
    const upAction = resolveCommitFileListKeyAction(files, 'src/c.ts', key('ArrowUp'));
    expect(upAction).toEqual({ type: 'select', file: files[1] });

    // 3. Enter 与 Space 切换当前文件的展开/收起
    const enterAction = resolveCommitFileListKeyAction(files, 'src/b.ts', key('Enter'));
    expect(enterAction).toEqual({ type: 'toggle_expand', file: files[1] });
    state = transitionCommitFileExpandOnKeyAction(state, enterAction);
    expect(state).toEqual({ selectedFilePath: 'src/b.ts', isExpanded: false });

    const spaceAction = resolveCommitFileListKeyAction(files, 'src/b.ts', key(' '));
    expect(spaceAction).toEqual({ type: 'toggle_expand', file: files[1] });
    state = transitionCommitFileExpandOnKeyAction(state, spaceAction);
    expect(state).toEqual({ selectedFilePath: 'src/b.ts', isExpanded: true });

    // 4. 修饰键与空列表忽略
    expect(resolveCommitFileListKeyAction(files, 'src/a.ts', key('Enter', { metaKey: true }))).toEqual({
      type: 'none',
    });
    expect(resolveCommitFileListKeyAction([], null, key('ArrowDown'))).toEqual({ type: 'none' });
  });

  it('evaluateLargeDiffSummary 精确区分常规多 Hunk 小文本、默认折叠大文本与分片摘要大 Diff，且计数与提示准确无失真', () => {
    // 1. 普通单 Hunk 小文本 -> 不触发大 Diff 摘要
    const smallLines = makeTextDiffLines('hunk-0', 12);
    const small = makeCommitDiff({
      totalLines: smallLines.length,
      totalBytes: 512,
      totalChunks: 1,
      lines: smallLines,
    });
    expect(evaluateLargeDiffSummary(small).isLarge).toBe(false);
    expect(evaluateLargeDiffSummary(small).mode).toBe('none');

    // 1b. P1-1 回归：真实后端形态的多 Hunk 小文本文件（hunkCount: 2, totalChunks: 2, totalLines: 8）绝不误判为大 Diff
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
    const multiHunkSmallLines = [
      ...makeTextDiffLines('hunk-0', 4, 1),
      ...makeTextDiffLines('hunk-1', 4, 40),
    ];
    const multiHunkSmall = makeCommitDiff({
      repoPath: 'src/multi-hunk-small.ts',
      hunkCount: 2,
      totalChunks: 2,
      totalLines: 8,
      totalBytes: 240,
      lines: multiHunkSmallLines,
      chunks: multiHunkSmallSlices,
    });
    const evalMultiHunkSmall = evaluateLargeDiffSummary(multiHunkSmall);
    expect(evalMultiHunkSmall.isLarge).toBe(false);
    expect(evalMultiHunkSmall.mode).toBe('none');
    expect(evalMultiHunkSmall.totalChunks).toBe(2);
    expect(evalMultiHunkSmall.loadedChunks).toBe(2);
    expect(evalMultiHunkSmall.nextUnloadedSlice).toBeNull();
    expect(
      resolveCommitFileKindHint(
        makeFileEntry('src/multi-hunk-small.ts', { additions: 4, deletions: 0 }),
        multiHunkSmall,
      ),
    ).toBeNull();

    // 2. 非文本差异（Image / ModeOnly / RenameOnly / Binary）-> 永不误折叠
    expect(evaluateLargeDiffSummary(makeImageCommitDiff('img')).isLarge).toBe(false);
    expect(evaluateLargeDiffSummary(makeCommitDiff({ kind: 'ModeOnly', totalLines: 0, lines: [] })).isLarge).toBe(
      false,
    );
    expect(evaluateLargeDiffSummary(makeCommitDiff({ kind: 'RenameOnly', totalLines: 0, lines: [] })).isLarge).toBe(
      false,
    );
    expect(
      evaluateLargeDiffSummary(makeCommitDiff({ kind: 'Binary', totalBytes: 5_000_000, lines: [] })).isLarge,
    ).toBe(false);

    // 3a. 非 summaryOnly 的超行数大文本 Diff（全量返回多 Hunk）-> folded_preview 且全部分片均已载入
    const fullLargeLines = [
      ...makeTextDiffLines('hunk-0', 200, 1),
      ...makeTextDiffLines('hunk-1', 200, 300),
    ];
    const largeByLines = makeCommitDiff({
      repoPath: 'src/large-lines.ts',
      totalLines: LARGE_DIFF_LINE_THRESHOLD,
      totalBytes: 24_000,
      hunkCount: 2,
      totalChunks: 2,
      lines: fullLargeLines,
      chunks: [
        {
          hunkId: 'hunk-0',
          hunkIndex: 0,
          chunkIndex: 0,
          totalChunks: 1,
          offsetLines: 0,
          offsetBytes: 0,
          lineCount: 200,
          byteSize: 12_000,
        },
        {
          hunkId: 'hunk-1',
          hunkIndex: 1,
          chunkIndex: 0,
          totalChunks: 1,
          offsetLines: 0,
          offsetBytes: 0,
          lineCount: 200,
          byteSize: 12_000,
        },
      ],
    });
    const evalLines = evaluateLargeDiffSummary(largeByLines);
    expect(evalLines.isLarge).toBe(true);
    expect(evalLines.mode).toBe('folded_preview');
    expect(evalLines.totalChunks).toBe(2);
    expect(evalLines.loadedChunks).toBe(2);
    expect(evalLines.nextUnloadedSlice).toBeNull();
    expect(evalLines.reasons.some((r) => r.includes(`${LARGE_DIFF_LINE_THRESHOLD}`))).toBe(true);
    expect(evalLines.diffKey).toBe(buildLargeDiffIdentityKey(largeByLines));
    expect(
      resolveCommitFileKindHint(makeFileEntry('src/large-lines.ts'), largeByLines),
    ).toEqual({ kind: 'large', label: '分片大差异' });

    // 3b. 超字节体积阈值 -> folded_preview
    const byteLines = makeTextDiffLines('hunk-0', 80);
    const largeByBytes = makeCommitDiff({
      totalLines: byteLines.length,
      totalBytes: LARGE_DIFF_BYTE_THRESHOLD,
      lines: byteLines,
    });
    const evalBytes = evaluateLargeDiffSummary(largeByBytes);
    expect(evalBytes.isLarge).toBe(true);
    expect(evalBytes.mode).toBe('folded_preview');
    expect(evalBytes.loadedChunks).toBe(1);
    expect(evalBytes.totalChunks).toBe(1);

    // 3c. 单 Hunk 拆分为多片（slice.totalChunks > 1），即使行数与字节低于阈值也触发折叠保护
    const splitHunkLines = makeTextDiffLines('hunk-0', 120);
    const splitHunkSlices: DiffChunkSlice[] = [
      {
        hunkId: 'hunk-0',
        hunkIndex: 0,
        chunkIndex: 0,
        totalChunks: 2,
        offsetLines: 0,
        offsetBytes: 0,
        lineCount: 60,
        byteSize: 4096,
      },
      {
        hunkId: 'hunk-0',
        hunkIndex: 0,
        chunkIndex: 1,
        totalChunks: 2,
        offsetLines: 60,
        offsetBytes: 4096,
        lineCount: 60,
        byteSize: 4096,
      },
    ];
    const largeBySplitHunk = makeCommitDiff({
      repoPath: 'src/split-hunk.ts',
      hunkCount: 1,
      totalChunks: 2,
      totalLines: 120,
      totalBytes: 8192,
      lines: splitHunkLines,
      chunks: splitHunkSlices,
    });
    const evalSplitHunk = evaluateLargeDiffSummary(largeBySplitHunk);
    expect(evalSplitHunk.isLarge).toBe(true);
    expect(evalSplitHunk.mode).toBe('folded_preview');
    expect(evalSplitHunk.totalChunks).toBe(2);
    expect(evalSplitHunk.loadedChunks).toBe(2);
    expect(evalSplitHunk.nextUnloadedSlice).toBeNull();
    expect(
      resolveCommitFileKindHint(makeFileEntry('src/split-hunk.ts'), largeBySplitHunk),
    ).toEqual({ kind: 'large', label: '分片大差异' });

    // 3d. 未全量加载单分片响应（含多 Hunk chunkIndex === 0 场景）：精确统计 loadedChunks / totalChunks，不跳过其他 Hunk
    const partialMultiHunkSlices: DiffChunkSlice[] = [
      {
        hunkId: 'hunk-0',
        hunkIndex: 0,
        chunkIndex: 0,
        totalChunks: 1,
        offsetLines: 0,
        offsetBytes: 0,
        lineCount: 20,
        byteSize: 1024,
      },
      {
        hunkId: 'hunk-1',
        hunkIndex: 1,
        chunkIndex: 0,
        totalChunks: 1,
        offsetLines: 0,
        offsetBytes: 0,
        lineCount: 20,
        byteSize: 1024,
      },
      {
        hunkId: 'hunk-2',
        hunkIndex: 2,
        chunkIndex: 0,
        totalChunks: 1,
        offsetLines: 0,
        offsetBytes: 0,
        lineCount: 20,
        byteSize: 1024,
      },
    ];
    const partialMultiHunkDiff = makeCommitDiff({
      repoPath: 'src/partial-multi-hunk.ts',
      hunkCount: 3,
      chunkIndex: 0,
      totalChunks: 3,
      totalLines: 60,
      totalBytes: 3072,
      lines: makeTextDiffLines('hunk-0', 20),
      chunks: partialMultiHunkSlices,
    });
    const evalPartial0 = evaluateLargeDiffSummary(partialMultiHunkDiff, new Map());
    expect(evalPartial0.isLarge).toBe(true);
    expect(evalPartial0.mode).toBe('folded_preview');
    expect(evalPartial0.totalChunks).toBe(3);
    expect(evalPartial0.loadedChunks).toBe(1);
    expect(evalPartial0.nextUnloadedSlice).toEqual(partialMultiHunkSlices[1]);
    expect(evalPartial0.metricsText).toContain('1/3');

    const evalPartial1 = evaluateLargeDiffSummary(
      partialMultiHunkDiff,
      new Map([['1:0', makeTextDiffLines('hunk-1', 20)]]),
    );
    expect(evalPartial1.loadedChunks).toBe(2);
    expect(evalPartial1.totalChunks).toBe(3);
    expect(evalPartial1.nextUnloadedSlice).toEqual(partialMultiHunkSlices[2]);
    expect(evalPartial1.metricsText).toContain('2/3');

    const evalPartialAll = evaluateLargeDiffSummary(
      partialMultiHunkDiff,
      new Map([
        ['1:0', makeTextDiffLines('hunk-1', 20)],
        ['2:0', makeTextDiffLines('hunk-2', 20)],
      ]),
    );
    expect(evalPartialAll.loadedChunks).toBe(3);
    expect(evalPartialAll.totalChunks).toBe(3);
    expect(evalPartialAll.nextUnloadedSlice).toBeNull();
    expect(evalPartialAll.metricsText).toContain('3/3');

    // 3e. 单 Hunk 多片未全量加载响应（hunk-0 3 片仅载入 chunk 0）
    const partialSingleHunkSlices: DiffChunkSlice[] = [
      {
        hunkId: 'hunk-0',
        hunkIndex: 0,
        chunkIndex: 0,
        totalChunks: 3,
        offsetLines: 0,
        offsetBytes: 0,
        lineCount: 50,
        byteSize: 2048,
      },
      {
        hunkId: 'hunk-0',
        hunkIndex: 0,
        chunkIndex: 1,
        totalChunks: 3,
        offsetLines: 50,
        offsetBytes: 2048,
        lineCount: 50,
        byteSize: 2048,
      },
      {
        hunkId: 'hunk-0',
        hunkIndex: 0,
        chunkIndex: 2,
        totalChunks: 3,
        offsetLines: 100,
        offsetBytes: 4096,
        lineCount: 50,
        byteSize: 2048,
      },
    ];
    const partialSingleHunkDiff = makeCommitDiff({
      repoPath: 'src/partial-single-hunk.ts',
      hunkCount: 1,
      chunkIndex: 0,
      totalChunks: 3,
      totalLines: 150,
      totalBytes: 6144,
      lines: makeTextDiffLines('hunk-0', 50),
      chunks: partialSingleHunkSlices,
    });
    const evalSingleChunk0 = evaluateLargeDiffSummary(partialSingleHunkDiff, new Map());
    expect(evalSingleChunk0.loadedChunks).toBe(1);
    expect(evalSingleChunk0.totalChunks).toBe(3);
    expect(evalSingleChunk0.nextUnloadedSlice).toEqual(partialSingleHunkSlices[1]);

    const evalSingleChunk1 = evaluateLargeDiffSummary(
      partialSingleHunkDiff,
      new Map([['0:1', makeTextDiffLines('hunk-0', 50, 51)]]),
    );
    expect(evalSingleChunk1.loadedChunks).toBe(2);
    expect(evalSingleChunk1.totalChunks).toBe(3);
    expect(evalSingleChunk1.nextUnloadedSlice).toEqual(partialSingleHunkSlices[2]);

    // 不同父节点或不同忽略空白设置生成不同 diffKey，确保绝不串解锁
    const otherParentKey = buildLargeDiffIdentityKey({
      ...largeByLines,
      parentOid: makeOid(999),
    });
    const otherIwKey = buildLargeDiffIdentityKey({
      ...largeByLines,
      ignoreWhitespace: true,
    });
    expect(otherParentKey).not.toBe(evalLines.diffKey);
    expect(otherIwKey).not.toBe(evalLines.diffKey);

    // 4. summaryOnly: true 分片大 Diff -> chunked_summary，随 expandedChunks 推进下一分片指针
    const slice0: DiffChunkSlice = {
      hunkId: 'hunk-0',
      hunkIndex: 0,
      chunkIndex: 0,
      totalChunks: 1,
      offsetLines: 0,
      offsetBytes: 0,
      lineCount: 100,
      byteSize: 4096,
    };
    const slice1: DiffChunkSlice = {
      hunkId: 'hunk-1',
      hunkIndex: 1,
      chunkIndex: 0,
      totalChunks: 1,
      offsetLines: 0,
      offsetBytes: 0,
      lineCount: 120,
      byteSize: 5120,
    };
    const chunkedDiff = makeCommitDiff({
      summaryOnly: true,
      truncatedReasons: ['MaxLines', 'MaxBytes'],
      totalLines: 5000,
      totalBytes: 800_000,
      hunkCount: 2,
      totalChunks: 2,
      lines: [],
      chunks: [slice0, slice1],
    });
    const evalChunk0 = evaluateLargeDiffSummary(chunkedDiff, new Map());
    expect(evalChunk0.isLarge).toBe(true);
    expect(evalChunk0.mode).toBe('chunked_summary');
    expect(evalChunk0.loadedChunks).toBe(0);
    expect(evalChunk0.nextUnloadedSlice).toEqual(slice0);
    expect(evalChunk0.metricsText).toContain('0/2');

    const dummyLine: DiffLine = {
      kind: 'Addition',
      hunkId: 'hunk-0',
      oldLineNumber: null,
      newLineNumber: 1,
      content: 'line',
    };
    const evalChunk1 = evaluateLargeDiffSummary(chunkedDiff, new Map([['0:0', [dummyLine]]]));
    expect(evalChunk1.loadedChunks).toBe(1);
    expect(evalChunk1.nextUnloadedSlice).toEqual(slice1);

    const evalChunkDone = evaluateLargeDiffSummary(
      chunkedDiff,
      new Map([
        ['0:0', [dummyLine]],
        ['1:0', [dummyLine]],
      ]),
    );
    expect(evalChunkDone.loadedChunks).toBe(2);
    expect(evalChunkDone.nextUnloadedSlice).toBeNull();
  });

  it('特殊类型提示与多类型 Diff 元数据辅助逻辑覆盖图片/纯权限/纯重命名/复合元数据/二进制', () => {
    const imgEntry = makeFileEntry('assets/banner.png', { additions: null, deletions: null });
    expect(resolveCommitFileKindHint(imgEntry, null)).toEqual({ kind: 'binary', label: '二进制' });
    expect(
      resolveCommitFileKindHint(imgEntry, makeImageCommitDiff('banner', { repoPath: 'assets/banner.png' })),
    ).toEqual({ kind: 'image', label: '图片' });

    const chmodEntry = makeFileEntry('scripts/run.sh', { additions: 0, deletions: 0 });
    const modeOnlyDiff = makeCommitDiff({
      repoPath: 'scripts/run.sh',
      kind: 'ModeOnly',
      oldMode: '100644',
      newMode: '100755',
      lines: [],
      hunkCount: 0,
    });
    expect(isPureMetadataDiff(modeOnlyDiff)).toBe(true);
    expect(resolveCommitFileKindHint(chmodEntry, modeOnlyDiff)).toEqual({
      kind: 'mode_only',
      label: '仅权限',
    });
    expect(describeGitFileMode('100644')).toContain('普通文件');
    expect(describeGitFileMode('100755')).toContain('可执行文件');
    expect(buildDiffHeaderMeta(modeOnlyDiff).modeChangeText).toBe('100644 → 100755');

    const renameEntry = makeFileEntry('src/new.ts', {
      status: 'Renamed',
      oldPath: 'src/old.ts',
      additions: 0,
      deletions: 0,
    });
    expect(resolveCommitFileKindHint(renameEntry, null)).toEqual({
      kind: 'rename_only',
      label: '纯重命名',
    });
    const compoundDiff = makeCommitDiff({
      repoPath: 'src/new.ts',
      kind: 'RenameOnly',
      oldPath: 'src/old.ts',
      newPath: 'src/new.ts',
      oldMode: '100644',
      newMode: '100755',
      lines: [],
      hunkCount: 0,
    });
    expect(isCompoundPureMetadataDiff(compoundDiff)).toBe(true);
    expect(resolveCommitFileKindHint(renameEntry, compoundDiff)).toEqual({
      kind: 'mode_only',
      label: '重命名·权限',
    });
    expect(buildDiffHeaderMeta(compoundDiff).renameText).toBe('src/old.ts → src/new.ts');

    const binEntry = makeFileEntry('assets/data.bin', { additions: null, deletions: null });
    expect(formatCommitDiffStats(binEntry)).toBe('二进制');
    expect(getCommitFileStatusBadge('Conflicted')).toMatchObject({
      code: '!',
      tone: 'conflicted',
    });
  });
});

describe('UI-4 · 静态红线、零硬编码样式与深浅主题 / 900px 窄窗 Token 1:1 对称性自检', () => {
  it('全部 UI-4 组件零非法断言/调试日志/裸 px/硬编码 hex，且 app.css 深浅主题与窄窗 Token 完全对称无孤儿', () => {
    const componentFiles = [
      'src/components/commit-list/CommitDetails.svelte',
      'src/components/commit-list/CommitDetailsHeader.svelte',
      'src/components/commit-list/CommitDetailsParentBar.svelte',
      'src/components/commit-list/CommitDetailsFilesPane.svelte',
      'src/components/commit-list/CommitDetailsDiffPane.svelte',
      'src/components/commit-list/CommitDetailsStatePanels.svelte',
      'src/components/diff-viewer/DiffViewerToolbar.svelte',
    ];

    for (const relPath of componentFiles) {
      const source = fs.readFileSync(path.join(REPO_ROOT, relPath), 'utf8');
      expect(source).not.toMatch(/\bas\s+unknown\s+as\b/);
      expect(source).not.toMatch(/\bconsole\.(?:log|debug)\s*\(/);
      expect(source).not.toMatch(/@ts-(?:ignore|expect-error|nocheck)\b/);
      expect(source).not.toMatch(/@tauri-apps\/api/);

      const styleMatch = /<style[^>]*>([\s\S]*?)<\/style>/i.exec(source);
      expect(styleMatch, `Expected <style> in ${relPath}`).not.toBeNull();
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

    const parseDetailsTokens = (block: string): Map<string, string> => {
      const tokens = new Map<string, string>();
      for (const match of block.matchAll(/(--details-[a-z0-9-]+)\s*:\s*([^;]+);/gi)) {
        tokens.set(match[1], match[2].trim());
      }
      return tokens;
    };

    const rootBlock = extractRuleBlock(appCss, ':root {');
    const compactBlock = extractRuleBlock(appCss, '@media (max-width: 960px)');
    const systemDarkBlock = extractRuleBlock(appCss, '@media (prefers-color-scheme: dark)');
    const explicitDarkBlock = extractRuleBlock(appCss, ':root[data-theme="dark"]');

    const rootTokens = parseDetailsTokens(rootBlock);
    const compactTokens = parseDetailsTokens(compactBlock);
    const systemDarkTokens = parseDetailsTokens(systemDarkBlock);
    const explicitDarkTokens = parseDetailsTokens(explicitDarkBlock);

    // 系统深色与显式深色两处的 UI-4 颜色 Token 键值严格 1:1 对称
    const sysDarkKeys = [...systemDarkTokens.keys()].sort();
    const expDarkKeys = [...explicitDarkTokens.keys()].sort();
    expect(sysDarkKeys.length).toBeGreaterThanOrEqual(10);
    expect(sysDarkKeys).toEqual(expDarkKeys);
    for (const key of sysDarkKeys) {
      expect(systemDarkTokens.get(key), `Dark mismatch for ${key}`).toBe(
        explicitDarkTokens.get(key),
      );
      expect(rootTokens.has(key), `Light :root missing ${key}`).toBe(true);
    }

    // 900px 窄窗收敛全部布局类 --details-* Token
    const rootLayoutKeys = [...rootTokens.keys()]
      .filter((key) => !systemDarkTokens.has(key))
      .sort();
    const compactKeys = [...compactTokens.keys()].sort();
    expect(compactKeys).toEqual(rootLayoutKeys);

    // 零孤儿 Token：每个在 src/app.css 定义的 --details-* Token 都在组件源码中被消费
    const combinedSource = componentFiles
      .map((relPath) => fs.readFileSync(path.join(REPO_ROOT, relPath), 'utf8'))
      .join('\n');
    for (const token of rootTokens.keys()) {
      expect(
        combinedSource,
        `Orphan UI-4 CSS token defined in src/app.css but unused: ${token}`,
      ).toContain(token);
    }

    // P2-2 & P2-3 静态回归：Live Region 空闲态不得使用 display: none，且提交详情无英文报错
    const headerSource = fs.readFileSync(
      path.join(REPO_ROOT, 'src/components/commit-list/CommitDetailsHeader.svelte'),
      'utf8',
    );
    const copyIdleRuleMatch = /\.copy-status-idle\s*\{([^}]*)\}/.exec(headerSource);
    expect(copyIdleRuleMatch).not.toBeNull();
    const copyIdleBody = copyIdleRuleMatch?.[1] ?? '';
    expect(copyIdleBody).not.toMatch(/display\s*:\s*none/i);
    expect(copyIdleBody).toContain('position: absolute;');
    expect(copyIdleBody).toContain('clip-path: inset(50%);');
    expect(headerSource).toMatch(/\.identity-section\s*\{[^}]*position\s*:\s*relative/i);

    const detailsSource = fs.readFileSync(
      path.join(REPO_ROOT, 'src/components/commit-list/CommitDetails.svelte'),
      'utf8',
    );
    expect(detailsSource).not.toContain('Clipboard API unavailable');
    expect(detailsSource).toContain('剪贴板接口不可用');
  });
});
