// a05: 快照刷新后自动同步选中文件与单侧/半选 Diff 基准（P1-04）

import { afterEach, describe, expect, it, vi } from 'vitest';
import { setIpcTransportAdapter, type DiffBasis, type FileStatusEntry } from '$lib/ipc';
import * as AppModule from '../../src/App.svelte';
import { readModuleExport } from './a-shared';

const resolveFileAndDiffBasisAfterSnapshot = readModuleExport<
  (params: {
    files: readonly FileStatusEntry[];
    currentSelectedPath: string | null;
    currentBasis: DiffBasis;
    switchedRepo: boolean;
  }) => { selectedPath: string | null; diffBasis: DiffBasis }
>(AppModule, 'resolveFileAndDiffBasisAfterSnapshot');

describe('a05 UI Acceptance', () => {
  afterEach(() => {
    setIpcTransportAdapter(null);
    vi.unstubAllGlobals();
  });

  it('a05: verifies resolveFileAndDiffBasisAfterSnapshot syncs single-sided Staged/Unstaged basis and preserves half-staged selection', () => {
    const stagedOnlyFiles: FileStatusEntry[] = [
      {
        repoPath: 'src/staged.ts',
        displayPath: 'src/staged.ts',
        indexStatus: 'Modified',
        worktreeStatus: 'Unmodified',
        oldPath: null,
        isConflicted: false,
      },
    ];
    expect(
      resolveFileAndDiffBasisAfterSnapshot({
        files: stagedOnlyFiles,
        currentSelectedPath: 'src/staged.ts',
        currentBasis: 'Unstaged',
        switchedRepo: false,
      }),
    ).toEqual({ selectedPath: 'src/staged.ts', diffBasis: 'Staged' });

    const halfStagedFiles: FileStatusEntry[] = [
      {
        repoPath: 'src/partial.ts',
        displayPath: 'src/partial.ts',
        indexStatus: 'Modified',
        worktreeStatus: 'Modified',
        oldPath: null,
        isConflicted: false,
      },
    ];
    expect(
      resolveFileAndDiffBasisAfterSnapshot({
        files: halfStagedFiles,
        currentSelectedPath: 'src/partial.ts',
        currentBasis: 'Staged',
        switchedRepo: false,
      }),
    ).toEqual({ selectedPath: 'src/partial.ts', diffBasis: 'Staged' });
    expect(
      resolveFileAndDiffBasisAfterSnapshot({
        files: halfStagedFiles,
        currentSelectedPath: 'src/partial.ts',
        currentBasis: 'Unstaged',
        switchedRepo: false,
      }),
    ).toEqual({ selectedPath: 'src/partial.ts', diffBasis: 'Unstaged' });
  });
});
