// Diff 请求/响应 DTO 与体积保护阈值常量

/** Diff 载体类型 */
export type DiffKind = 'Text' | 'Image' | 'ModeOnly' | 'RenameOnly' | 'Binary';

/** Diff 对比基准 */
export type DiffBasis = 'Unstaged' | 'Staged' | 'Commit';

/** Diff 触发摘要模式的维度原因 */
export type DiffTruncatedReason = 'MaxLines' | 'MaxBytes' | 'MaxLineChars';

/** 文本 Diff 行类型 */
export type DiffLineKind = 'Context' | 'Addition' | 'Deletion' | 'NoNewline';

/** 文本 Diff 单行结构（含旧新行号与稳定 hunkId） */
export interface DiffLine {
  kind: DiffLineKind;
  hunkId: string;
  oldLineNumber: number | null;
  newLineNumber: number | null;
  content: string;
}

/** 分块切片定位元信息 */
export interface DiffChunkSlice {
  hunkId: string;
  hunkIndex: number;
  chunkIndex: number;
  totalChunks: number;
  offsetLines: number;
  offsetBytes: number;
  lineCount: number;
  byteSize: number;
}

/** 单侧图片预览元数据 */
export interface ImageSideMetadata {
  fingerprint: string;
  previewHandle: string | null;
  width: number;
  height: number;
  byteSize: number;
  format: string;
}

/** 图片 Diff 两侧对比元数据 */
export interface ImageDiffMetadata {
  oldSide: ImageSideMetadata | null;
  newSide: ImageSideMetadata | null;
}

/** 冻结的 Diff 体积保护阈值配置 */
export interface DiffThresholds {
  maxDiffLines: number;
  maxDiffBytes: number;
  maxDiffLineChars: number;
  diffChunkMaxLines: number;
  diffChunkMaxBytes: number;
}

/** 前后端同源冻结的 Diff 阈值常量 */
export const DEFAULT_DIFF_THRESHOLDS: DiffThresholds = {
  maxDiffLines: 3000,
  maxDiffBytes: 524288,
  maxDiffLineChars: 2000,
  diffChunkMaxLines: 500,
  diffChunkMaxBytes: 131072,
};

/** 请求单个路径 Diff 的入参 */
export interface DiffRequest {
  repoId: string;
  repoPath: string;
  basis: DiffBasis;
  ignoreWhitespace: boolean;
  stateVersion: number;
  indexVersion: number;
  requestId?: string | null;
  hunkIndex?: number | null;
  chunkIndex?: number | null;
  /** `basis === 'Commit'` 时必传的目标提交 OID（M1.1 P1-06） */
  commitOid?: string | null;
  /** `basis === 'Commit'` 时的对比父提交 OID；`null`/`undefined` 表示根提交相对空树语义（M1.1 P1-06） */
  parentOid?: string | null;
}

/** 单个路径 Diff 的响应 DTO */
export interface DiffResponse {
  repoId: string;
  repoPath: string;
  displayPath: string;
  basis: DiffBasis;
  kind: DiffKind;
  stateVersion: number;
  indexVersion: number;
  requestId?: string | null;
  ignoreWhitespace: boolean;
  sourceFingerprint: string;
  totalLines: number;
  totalBytes: number;
  maxLineChars: number;
  summaryOnly: boolean;
  truncatedReasons: DiffTruncatedReason[];
  oldMode: string | null;
  newMode: string | null;
  oldPath: string | null;
  newPath: string | null;
  hunkCount: number;
  chunkIndex: number;
  totalChunks: number;
  offsetLines: number;
  offsetBytes: number;
  lines: DiffLine[];
  chunks: DiffChunkSlice[];
  contentText: string | null;
  imageDiff: ImageDiffMetadata | null;
  /** `basis === 'Commit'` 时回显的目标提交 OID（M1.1 P1-06） */
  commitOid?: string | null;
  /** `basis === 'Commit'` 时回显的对比父提交 OID；根提交相对空树语义为 `null`（M1.1 P1-06） */
  parentOid?: string | null;
}
