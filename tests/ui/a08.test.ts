// a08: Diff 三阈值与分块上限契约一致性校验

import fs from 'node:fs';
import path from 'node:path';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { DEFAULT_DIFF_THRESHOLDS, setIpcTransportAdapter } from '$lib/ipc';
import { REPO_ROOT } from './a-shared';

describe('a08 UI Acceptance', () => {
  afterEach(() => {
    setIpcTransportAdapter(null);
    vi.unstubAllGlobals();
  });

  it('a08: verifies frontend DEFAULT_DIFF_THRESHOLDS strictly match shared thresholds.json contract', () => {
    const raw = fs.readFileSync(
      path.join(REPO_ROOT, 'tests/fixtures/contracts/thresholds.json'),
      'utf8',
    );
    const doc = JSON.parse(raw) as { diffThresholds: typeof DEFAULT_DIFF_THRESHOLDS };
    expect(DEFAULT_DIFF_THRESHOLDS).toEqual(doc.diffThresholds);
    expect(DEFAULT_DIFF_THRESHOLDS.maxDiffLines).toBe(3000);
    expect(DEFAULT_DIFF_THRESHOLDS.maxDiffBytes).toBe(524288);
    expect(DEFAULT_DIFF_THRESHOLDS.maxDiffLineChars).toBe(2000);
    expect(DEFAULT_DIFF_THRESHOLDS.diffChunkMaxLines).toBe(500);
    expect(DEFAULT_DIFF_THRESHOLDS.diffChunkMaxBytes).toBe(131072);
  });
});
