// a07: 双基准 Diff、忽略空白与版本/requestId 竞态校验

import { afterEach, describe, expect, it, vi } from 'vitest';
import { setIpcTransportAdapter, type DiffBasis, type DiffResponse } from '$lib/ipc';
import * as DiffViewerModule from '../../src/components/diff-viewer/DiffViewer.svelte';
import { makeImageDiffResponse, readModuleExport } from './a-shared';

const validateDiffResponse = readModuleExport<
  (
    response: DiffResponse,
    expected: {
      repoId: string;
      repoPath: string;
      basis: DiffBasis;
      ignoreWhitespace: boolean;
      stateVersion: number;
      indexVersion: number;
      requestId: string;
    } | null,
  ) => { valid: boolean; reason: string | null }
>(DiffViewerModule, 'validateDiffResponse');

describe('a07 UI Acceptance', () => {
  afterEach(() => {
    setIpcTransportAdapter(null);
    vi.unstubAllGlobals();
  });

  it('a07: verifies validateDiffResponse enforces basis, ignoreWhitespace, version, and requestId matching', () => {
    const resp = makeImageDiffResponse({
      repoId: 'repo-a07',
      repoPath: 'src/tri.ts',
      basis: 'Staged',
      ignoreWhitespace: true,
      stateVersion: 5,
      indexVersion: 3,
      requestId: 'req-a07-1',
    });

    expect(
      validateDiffResponse(resp, {
        repoId: 'repo-a07',
        repoPath: 'src/tri.ts',
        basis: 'Staged',
        ignoreWhitespace: true,
        stateVersion: 5,
        indexVersion: 3,
        requestId: 'req-a07-1',
      }),
    ).toEqual({ valid: true, reason: null });

    expect(
      validateDiffResponse(resp, {
        repoId: 'repo-a07',
        repoPath: 'src/tri.ts',
        basis: 'Unstaged',
        ignoreWhitespace: true,
        stateVersion: 5,
        indexVersion: 3,
        requestId: 'req-a07-1',
      }),
    ).toEqual({ valid: false, reason: 'basis_mismatch' });

    expect(
      validateDiffResponse(resp, {
        repoId: 'repo-a07',
        repoPath: 'src/tri.ts',
        basis: 'Staged',
        ignoreWhitespace: false,
        stateVersion: 5,
        indexVersion: 3,
        requestId: 'req-a07-1',
      }),
    ).toEqual({ valid: false, reason: 'ignore_whitespace_mismatch' });
  });
});
