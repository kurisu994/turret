// a04: 切仓代际防护拒收旧仓迟到快照与 Diff 回调

import { afterEach, describe, expect, it, vi } from 'vitest';
import { setIpcTransportAdapter } from '$lib/ipc';
import { createRepoStore } from '$stores/repo.svelte';
import { makeImageDiffResponse, makeSnapshot } from './a-shared';

describe('a04 UI Acceptance', () => {
  afterEach(() => {
    setIpcTransportAdapter(null);
    vi.unstubAllGlobals();
  });

  it('a04: verifies repoStore generation guard rejects late cross-repo snapshots and Diff responses', () => {
    const repoStore = createRepoStore();
    const genA = repoStore.selectRepo('repo-A');
    const snapA = makeSnapshot({ repoId: 'repo-A', stateVersion: 1, indexVersion: 1 });
    expect(repoStore.applySnapshot(snapA, { generation: genA })).toBe(true);
    repoStore.beginDiffRequest({
      repoId: 'repo-A',
      repoPath: 'src/index.ts',
      basis: 'Staged',
      ignoreWhitespace: false,
      stateVersion: 1,
      indexVersion: 1,
      requestId: 'diff-req-A',
    });

    const genB = repoStore.selectRepo('repo-B');
    const snapB = makeSnapshot({ repoId: 'repo-B', stateVersion: 1, indexVersion: 1 });
    expect(repoStore.applySnapshot(snapB, { generation: genB })).toBe(true);

    const lateSnapA = makeSnapshot({ repoId: 'repo-A', stateVersion: 2, indexVersion: 2 });
    expect(repoStore.applySnapshot(lateSnapA, { generation: genA })).toBe(false);
    expect(repoStore.applySnapshot(lateSnapA, { generation: genB })).toBe(false);
    expect(
      repoStore.applyDiffResponse(
        makeImageDiffResponse({
          repoId: 'repo-A',
          repoPath: 'src/index.ts',
          stateVersion: 1,
          indexVersion: 1,
          requestId: 'diff-req-A',
        }),
        { generation: genA, requestId: 'diff-req-A' },
      ),
    ).toBe(false);
    expect(repoStore.activeRepoId).toBe('repo-B');
    expect(repoStore.snapshot?.repoId).toBe('repo-B');
  });
});
