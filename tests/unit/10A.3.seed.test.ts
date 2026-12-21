import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { afterEach, describe, expect, it } from 'vitest';
import { DEFAULT_DIFF_THRESHOLDS } from '$lib/ipc';
import {
  countUnicodeScalars,
  createMulberry32,
  generateRepoFiles,
  generateThresholdDiffSamples,
  materializeSeededTempDir,
  type MaterializedTempDir,
} from '../perf/support/seed';

const pendingCleanups: MaterializedTempDir[] = [];

afterEach(async () => {
  while (pendingCleanups.length > 0) {
    const handle = pendingCleanups.pop();
    if (handle !== undefined) {
      await handle.cleanup();
    }
  }
});

describe('10A.3 Deterministic Perf Seed Generator & Temp Dir Isolation', () => {
  it('produces identical PRNG sequences, file trees, and diff samples for identical seeds', () => {
    const rngA = createMulberry32(2026);
    const rngB = createMulberry32(2026);
    const seqA = Array.from({ length: 16 }, () => rngA.nextUint32());
    const seqB = Array.from({ length: 16 }, () => rngB.nextUint32());
    expect(seqA).toEqual(seqB);

    const filesA = generateRepoFiles(2026, {
      fileCount: 16,
      dirDepth: 3,
      linesPerFile: 8,
    });
    const filesB = generateRepoFiles(2026, {
      fileCount: 16,
      dirDepth: 3,
      linesPerFile: 8,
    });
    expect(filesA).toHaveLength(16);
    expect(filesA).toEqual(filesB);

    const samplesA = generateThresholdDiffSamples(2026);
    const samplesB = generateThresholdDiffSamples(2026);
    expect(samplesA).toEqual(samplesB);
  });

  it('produces distinct file trees and diff payloads when the seed changes', () => {
    const filesA = generateRepoFiles(1001, { fileCount: 12 });
    const filesB = generateRepoFiles(1002, { fileCount: 12 });
    expect(filesA).not.toEqual(filesB);

    const samplesA = generateThresholdDiffSamples(1001);
    const samplesB = generateThresholdDiffSamples(1002);
    expect(samplesA.overMaxLines.diffText).not.toBe(samplesB.overMaxLines.diffText);
    expect(samplesA.overMaxBytes.diffText).not.toBe(samplesB.overMaxBytes.diffText);
    expect(samplesA.overMaxLineChars.diffText).not.toBe(
      samplesB.overMaxLineChars.diffText,
    );
  });

  it('crosses each Diff protection threshold independently and accurately', () => {
    const samples = generateThresholdDiffSamples(4242);

    // 1. MAX_DIFF_LINES (3000)
    expect(samples.overMaxLines.dimension).toBe('maxLines');
    expect(samples.overMaxLines.lineCount).toBeGreaterThan(
      DEFAULT_DIFF_THRESHOLDS.maxDiffLines,
    );
    expect(samples.overMaxLines.byteLength).toBeLessThanOrEqual(
      DEFAULT_DIFF_THRESHOLDS.maxDiffBytes,
    );
    expect(samples.overMaxLines.maxLineChars).toBeLessThanOrEqual(
      DEFAULT_DIFF_THRESHOLDS.maxDiffLineChars,
    );

    // 2. MAX_DIFF_BYTES (512 KiB)
    expect(samples.overMaxBytes.dimension).toBe('maxBytes');
    expect(samples.overMaxBytes.byteLength).toBeGreaterThan(
      DEFAULT_DIFF_THRESHOLDS.maxDiffBytes,
    );
    expect(Buffer.byteLength(samples.overMaxBytes.diffText, 'utf8')).toBe(
      samples.overMaxBytes.byteLength,
    );
    expect(samples.overMaxBytes.lineCount).toBeLessThanOrEqual(
      DEFAULT_DIFF_THRESHOLDS.maxDiffLines,
    );
    expect(samples.overMaxBytes.maxLineChars).toBeLessThanOrEqual(
      DEFAULT_DIFF_THRESHOLDS.maxDiffLineChars,
    );

    // 3. MAX_DIFF_LINE_CHARS (2000 Unicode scalars)
    expect(samples.overMaxLineChars.dimension).toBe('maxLineChars');
    expect(samples.overMaxLineChars.maxLineChars).toBeGreaterThan(
      DEFAULT_DIFF_THRESHOLDS.maxDiffLineChars,
    );
    expect(samples.overMaxLineChars.lineCount).toBeLessThanOrEqual(
      DEFAULT_DIFF_THRESHOLDS.maxDiffLines,
    );
    expect(samples.overMaxLineChars.byteLength).toBeLessThanOrEqual(
      DEFAULT_DIFF_THRESHOLDS.maxDiffBytes,
    );
    expect(countUnicodeScalars('a🚀b')).toBe(3);
  });

  it('materializes independent temp directories under os.tmpdir() and cleans them up completely', async () => {
    const files = generateRepoFiles(777, {
      fileCount: 6,
      dirDepth: 3,
      linesPerFile: 5,
    });

    const dirA = await materializeSeededTempDir(777, files);
    pendingCleanups.push(dirA);
    const dirB = await materializeSeededTempDir(777, files);
    pendingCleanups.push(dirB);

    expect(dirA.dirPath).not.toBe(dirB.dirPath);
    expect(dirA.dirPath.startsWith(os.tmpdir())).toBe(true);
    expect(dirB.dirPath.startsWith(os.tmpdir())).toBe(true);
    expect(fs.existsSync(dirA.dirPath)).toBe(true);
    expect(fs.existsSync(dirB.dirPath)).toBe(true);
    expect(dirA.filePaths).toHaveLength(files.length);

    for (const file of files) {
      const contentA = fs.readFileSync(
        path.join(dirA.dirPath, file.relativePath),
        'utf8',
      );
      const contentB = fs.readFileSync(
        path.join(dirB.dirPath, file.relativePath),
        'utf8',
      );
      expect(contentA).toBe(file.content);
      expect(contentB).toBe(file.content);
    }

    await dirA.cleanup();
    expect(fs.existsSync(dirA.dirPath)).toBe(false);
    expect(fs.existsSync(dirB.dirPath)).toBe(true);

    await dirB.cleanup();
    expect(fs.existsSync(dirB.dirPath)).toBe(false);
  });

  it('rejects escaping relative paths without leaving orphaned temp directories', async () => {
    const prefix = 'turret-seed-888-';
    const before = new Set(
      fs.readdirSync(os.tmpdir()).filter((name) => name.startsWith(prefix)),
    );

    await expect(
      materializeSeededTempDir(888, [
        { relativePath: '../escape.txt', content: 'bad' },
      ]),
    ).rejects.toThrow(/escapes temp dir/);

    const leaked = fs
      .readdirSync(os.tmpdir())
      .filter((name) => name.startsWith(prefix) && !before.has(name));
    expect(leaked).toEqual([]);
  });

  it('cleans up temp directory when file and nested directory paths conflict (a vs a/b)', async () => {
    const conflictSeed = 999_101;
    const prefix = `turret-seed-${conflictSeed}-`;
    const before = new Set(
      fs.readdirSync(os.tmpdir()).filter((name) => name.startsWith(prefix)),
    );

    await expect(
      materializeSeededTempDir(conflictSeed, [
        { relativePath: 'a', content: 'file-content' },
        { relativePath: 'a/b', content: 'nested-under-file' },
      ]),
    ).rejects.toThrow();

    const leaked = fs
      .readdirSync(os.tmpdir())
      .filter((name) => name.startsWith(prefix) && !before.has(name));
    expect(leaked).toEqual([]);
  });
});
