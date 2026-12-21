// 10A.3 性能与大规模阈值样本确定性种子生成器（Mulberry32 PRNG + 隔离临时目录落盘与清理）

import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { DEFAULT_DIFF_THRESHOLDS } from '$lib/ipc';

/** Mulberry32 确定性伪随机数生成器接口 */
export interface SeededPrng {
  nextUint32(): number;
  nextFloat(): number;
  nextInt(minInclusive: number, maxExclusive: number): number;
  nextHex(length: number): string;
}

/** 构造基于 Mulberry32 算法的 32 位确定性 PRNG */
export function createMulberry32(seed: number): SeededPrng {
  let state = seed >>> 0;

  const nextUint32 = (): number => {
    state = (state + 0x6d2b79f5) >>> 0;
    let t = Math.imul(state ^ (state >>> 15), 1 | state);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return (t ^ (t >>> 14)) >>> 0;
  };

  const nextFloat = (): number => nextUint32() / 0x1_0000_0000;

  const nextInt = (minInclusive: number, maxExclusive: number): number => {
    if (maxExclusive <= minInclusive) {
      return minInclusive;
    }
    const span = maxExclusive - minInclusive;
    return minInclusive + (nextUint32() % span);
  };

  const nextHex = (length: number): string => {
    let out = '';
    while (out.length < length) {
      out += nextUint32().toString(16).padStart(8, '0');
    }
    return out.slice(0, length);
  };

  return {
    nextUint32,
    nextFloat,
    nextInt,
    nextHex,
  };
}

/** 生成仓内文件树的可选配置 */
export interface GenerateRepoFilesOptions {
  fileCount?: number;
  dirDepth?: number;
  linesPerFile?: number;
}

/** 单条确定性仓库文件描述符 */
export interface SeededRepoFile {
  relativePath: string;
  content: string;
}

/** 按给定种子生成确定性的多目录仓库文件列表 */
export function generateRepoFiles(
  seed: number,
  options: GenerateRepoFilesOptions = {},
): SeededRepoFile[] {
  const rng = createMulberry32(seed);
  const fileCount = Math.max(0, Math.floor(options.fileCount ?? 24));
  const dirDepth = Math.max(1, Math.floor(options.dirDepth ?? 3));
  const linesPerFile = Math.max(1, Math.floor(options.linesPerFile ?? 10));

  const files: SeededRepoFile[] = [];
  for (let idx = 0; idx < fileCount; idx += 1) {
    const segments: string[] = ['src'];
    for (let depth = 1; depth < dirDepth; depth += 1) {
      const bucket = rng.nextInt(0, 4);
      segments.push(`mod_${depth}_${bucket}`);
    }
    const fileTag = rng.nextHex(8);
    segments.push(`file_${String(idx).padStart(4, '0')}_${fileTag}.ts`);
    const relativePath = segments.join('/');

    const lines: string[] = [
      `// seed=${seed >>> 0} file=${idx} tag=${fileTag}`,
      `export const FILE_TAG_${idx} = '${fileTag}';`,
    ];
    for (let lineIdx = 2; lineIdx < linesPerFile; lineIdx += 1) {
      lines.push(
        `export const val_${idx}_${lineIdx} = ${rng.nextUint32()};`,
      );
    }

    files.push({
      relativePath,
      content: `${lines.join('\n')}\n`,
    });
  }

  return files;
}

/** 超阈值 Diff 样本维度标识 */
export type ThresholdDimension = 'maxLines' | 'maxBytes' | 'maxLineChars';

/** 单个超阈值 Diff 测试样本 */
export interface ThresholdDiffSample {
  dimension: ThresholdDimension;
  filePath: string;
  diffText: string;
  lineCount: number;
  byteLength: number;
  maxLineChars: number;
}

/** 覆盖三大 Diff 体积保护阈值的确定性样本集合 */
export interface ThresholdDiffSamples {
  overMaxLines: ThresholdDiffSample;
  overMaxBytes: ThresholdDiffSample;
  overMaxLineChars: ThresholdDiffSample;
}

/** 按 Unicode 标量值统计单行字符数（与前端/Rust 共享阈值口径一致） */
export function countUnicodeScalars(line: string): number {
  return Array.from(line).length;
}

function measureDiffMetrics(diffText: string): {
  lineCount: number;
  byteLength: number;
  maxLineChars: number;
} {
  const lines = diffText.split('\n');
  if (lines.length > 0 && lines[lines.length - 1] === '') {
    lines.pop();
  }
  let maxLineChars = 0;
  for (const line of lines) {
    const count = countUnicodeScalars(line);
    if (count > maxLineChars) {
      maxLineChars = count;
    }
  }
  return {
    lineCount: lines.length,
    byteLength: Buffer.byteLength(diffText, 'utf8'),
    maxLineChars,
  };
}

/** 生成分别精确跨越 MAX_DIFF_LINES / MAX_DIFF_BYTES / MAX_DIFF_LINE_CHARS 的确定性 Diff 样本 */
export function generateThresholdDiffSamples(
  seed: number,
): ThresholdDiffSamples {
  const rng = createMulberry32(seed);

  // 1. 仅跨越 MAX_DIFF_LINES (3000)
  const targetLines = DEFAULT_DIFF_THRESHOLDS.maxDiffLines + 48;
  const lineTag = rng.nextHex(8);
  const linesBody: string[] = [
    'diff --git a/src/many_lines.txt b/src/many_lines.txt',
    '--- a/src/many_lines.txt',
    '+++ b/src/many_lines.txt',
    `@@ -0,0 +1,${targetLines} @@`,
  ];
  for (let i = 0; i < targetLines; i += 1) {
    linesBody.push(`+ln_${i}_${lineTag}_${rng.nextHex(6)}`);
  }
  const overLinesText = `${linesBody.join('\n')}\n`;
  const overLinesMetrics = measureDiffMetrics(overLinesText);

  // 2. 仅跨越 MAX_DIFF_BYTES (512 KiB)
  const bytesTag = rng.nextHex(8);
  const chunkLineCount = 540;
  const padding = 'x'.repeat(1024);
  const bytesBody: string[] = [
    'diff --git a/src/large_bytes.txt b/src/large_bytes.txt',
    '--- a/src/large_bytes.txt',
    '+++ b/src/large_bytes.txt',
    `@@ -0,0 +1,${chunkLineCount} @@`,
  ];
  for (let i = 0; i < chunkLineCount; i += 1) {
    bytesBody.push(`+b_${i}_${bytesTag}_${rng.nextHex(8)}_${padding}`);
  }
  const overBytesText = `${bytesBody.join('\n')}\n`;
  const overBytesMetrics = measureDiffMetrics(overBytesText);

  // 3. 仅跨越 MAX_DIFF_LINE_CHARS (2000 个 Unicode 标量值，含多字节字符)
  const charsTag = rng.nextHex(8);
  const targetChars = DEFAULT_DIFF_THRESHOLDS.maxDiffLineChars + 80;
  const prefix = `+long_${charsTag}_🚀中文_`;
  const prefixScalars = countUnicodeScalars(prefix);
  const repeatCount = Math.max(1, targetChars - prefixScalars);
  const longLine = `${prefix}${'a'.repeat(repeatCount)}`;
  const overCharsText = [
    'diff --git a/src/minified.min.js b/src/minified.min.js',
    '--- a/src/minified.min.js',
    '+++ b/src/minified.min.js',
    '@@ -0,0 +1,1 @@',
    longLine,
    '',
  ].join('\n');
  const overCharsMetrics = measureDiffMetrics(overCharsText);

  return {
    overMaxLines: {
      dimension: 'maxLines',
      filePath: 'src/many_lines.txt',
      diffText: overLinesText,
      ...overLinesMetrics,
    },
    overMaxBytes: {
      dimension: 'maxBytes',
      filePath: 'src/large_bytes.txt',
      diffText: overBytesText,
      ...overBytesMetrics,
    },
    overMaxLineChars: {
      dimension: 'maxLineChars',
      filePath: 'src/minified.min.js',
      diffText: overCharsText,
      ...overCharsMetrics,
    },
  };
}

/** 已落盘的隔离临时目录句柄与显式清理函数 */
export interface MaterializedTempDir {
  dirPath: string;
  filePaths: string[];
  cleanup(): Promise<void>;
}

/** 将种子文件集合落盘到 `os.tmpdir()` 下的独立临时目录中，并返回清理句柄 */
export async function materializeSeededTempDir(
  seed: number,
  files: readonly SeededRepoFile[],
): Promise<MaterializedTempDir> {
  const dirPath = await fs.promises.mkdtemp(
    path.join(os.tmpdir(), `turret-seed-${seed >>> 0}-`),
  );
  const resolvedRoot = path.resolve(dirPath);
  const filePaths: string[] = [];

  try {
    for (const file of files) {
      if (path.isAbsolute(file.relativePath)) {
        throw new Error(`Seeded file path must be relative: ${file.relativePath}`);
      }
      const targetPath = path.resolve(dirPath, file.relativePath);
      const relFromRoot = path.relative(resolvedRoot, targetPath);
      if (
        relFromRoot.length === 0 ||
        relFromRoot.startsWith('..') ||
        path.isAbsolute(relFromRoot)
      ) {
        throw new Error(`Seeded file path escapes temp dir: ${file.relativePath}`);
      }

      await fs.promises.mkdir(path.dirname(targetPath), { recursive: true });
      await fs.promises.writeFile(targetPath, file.content, 'utf8');
      filePaths.push(targetPath);
    }
  } catch (err) {
    fs.rmSync(dirPath, { recursive: true, force: true });
    throw err;
  }

  return {
    dirPath,
    filePaths,
    cleanup: async () => {
      await fs.promises.rm(dirPath, { recursive: true, force: true });
    },
  };
}
