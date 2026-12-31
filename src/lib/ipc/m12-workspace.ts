// M1.2（Wave 2A）Hunk 局部写、文件 Discard 与追加 .gitignore 的 DTO、常量与前置校验

import type { DiffBasis } from './diff';
import type { RepoSnapshot } from './models';
import type { M11ValidationResult } from './validation';
import {
  isPlainObject,
  validateAllowedKeys,
  validateExpectedStateVersionField,
  validateRequiredNonEmptyField,
  validateU32Field,
} from './validation';

/** 单个 Hunk 可执行的局部写动作常量 */
export const HUNK_ACTIONS = ['Stage', 'Unstage', 'Discard'] as const;

/** 单个 Hunk 可执行的局部写动作类型 */
export type HunkAction = (typeof HUNK_ACTIONS)[number];

/** 文件 Discard 处理方式常量 */
export const DISCARD_FILE_OUTCOME_KINDS = [
  'RestoredTracked',
  'TrashedUntracked',
] as const;

/** 文件 Discard 处理方式类型 */
export type DiscardFileOutcomeKind = (typeof DISCARD_FILE_OUTCOME_KINDS)[number];

/** 文件 Discard 目标在用户确认时的类型分类常量 */
export const DISCARD_TARGET_KINDS = [
  'RegularFile',
  'Symlink',
  'Directory',
  'Missing',
] as const;

/** 文件 Discard 目标在用户确认时的类型分类 */
export type DiscardTargetKind = (typeof DISCARD_TARGET_KINDS)[number];

/** 追加 `.gitignore` 规则粒度常量 */
export const IGNORE_RULE_MODES = ['ExactPath', 'Extension', 'Directory'] as const;

/** 追加 `.gitignore` 规则粒度类型 */
export type IgnoreRuleMode = (typeof IGNORE_RULE_MODES)[number];

/** 单 Hunk 局部写请求 DTO */
export interface ApplyHunkRequest {
  repoId: string;
  repoPath: string;
  basis: DiffBasis;
  action: HunkAction;
  hunkIndex: number;
  hunkId?: string | null;
  sourceFingerprint: string;
  ignoreWhitespace: boolean;
  operationId: string;
  expectedStateVersion: number;
  expectedIndexVersion: number;
}

/** 用户确认 Discard 时绑定的单个工作区目标快照锚点（按 kind 强制必填对应锚点字段与必填 preparationToken） */
export interface DiscardExpectedTarget {
  repoPath: string;
  kind: DiscardTargetKind;
  contentSha256?: string | null;
  byteLen?: number | null;
  identityToken?: string | null;
  directoryEntries?: string[] | null;
  preparationToken: string;
}

/** 路径词法校验目标平台语义（POSIX 允许字面反斜杠；Windows 将反斜杠视为路径分隔符，P1-R5-05） */
export type PathValidationPlatform = 'posix' | 'windows';

/** M1.2 请求校验可选上下文（默认按当前运行宿主平台自动识别路径规则） */
export interface M12ValidationOptions {
  pathPlatform?: PathValidationPlatform;
}

/** 识别当前运行宿主的路径分隔符语义（Windows 返回 `'windows'`，macOS/Linux 等返回 `'posix'`，P1-R5-05） */
export function detectHostPathPlatform(): PathValidationPlatform {
  const maybeProcess = (
    globalThis as { process?: { platform?: string } }
  ).process;
  if (typeof maybeProcess?.platform === 'string') {
    return maybeProcess.platform === 'win32' ? 'windows' : 'posix';
  }
  const maybeNav = (
    globalThis as {
      navigator?: { platform?: string; userAgent?: string };
    }
  ).navigator;
  const probe = `${maybeNav?.platform ?? ''} ${maybeNav?.userAgent ?? ''}`;
  if (/win/i.test(probe)) {
    return 'windows';
  }
  return 'posix';
}

/** 文件 Discard 只读预览/准备请求 DTO（前端凭此按需获取必填 expectedTargets 与绑定版本号） */
export interface PrepareDiscardFilesRequest {
  repoId: string;
  paths: string[];
}

/** 文件 Discard 只读预览/准备响应 DTO（返回已发布版本号与可直接回传的 expectedTargets） */
export interface PrepareDiscardFilesResponse {
  repoId: string;
  stateVersion: number;
  indexVersion: number;
  expectedTargets: DiscardExpectedTarget[];
}

/** 工作区文件 Discard 请求 DTO（expectedTargets 必填，省略或 null 一律拒绝） */
export interface DiscardFilesRequest {
  repoId: string;
  paths: string[];
  expectedTargets: DiscardExpectedTarget[];
  operationId: string;
  expectedStateVersion: number;
  expectedIndexVersion: number;
}

/** 单路径 Discard 结果回执 */
export interface DiscardFileResult {
  repoPath: string;
  kind: DiscardFileOutcomeKind;
  trashedPath?: string | null;
}

/** 混合批次部分失败、中途取消或结果不确定时的单条路径记录 */
export interface DiscardPendingItem {
  repoPath: string;
  reason: string;
  trashedPath?: string | null;
}

/** 工作区文件 Discard 响应 DTO */
export interface DiscardFilesResponse {
  snapshot: RepoSnapshot;
  results: DiscardFileResult[];
  pendingPaths?: DiscardPendingItem[];
  partialFailure?: boolean;
  cancelled?: boolean;
  errorMessage?: string | null;
  refreshFailed?: boolean;
  refreshError?: string | null;
}

/** 追加 `.gitignore` 规则请求 DTO（expectedIsDirectory 与 expectedRule 必填，省略或 null 一律拒绝） */
export interface AppendGitignoreRequest {
  repoId: string;
  repoPath: string;
  mode: IgnoreRuleMode;
  expectedIsDirectory: boolean;
  expectedRule: string;
  operationId: string;
  expectedStateVersion: number;
  expectedIndexVersion: number;
}

/** 追加 `.gitignore` 规则响应 DTO */
export interface AppendGitignoreResponse {
  snapshot: RepoSnapshot;
  rule: string;
  alreadyPresent: boolean;
}

/** 判定未知值是否为合法 HunkAction */
export function isHunkAction(value: unknown): value is HunkAction {
  return value === 'Stage' || value === 'Unstage' || value === 'Discard';
}

/** 判定未知值是否为合法 DiscardFileOutcomeKind */
export function isDiscardFileOutcomeKind(
  value: unknown,
): value is DiscardFileOutcomeKind {
  return value === 'RestoredTracked' || value === 'TrashedUntracked';
}

/** 判定未知值是否为合法 DiscardTargetKind */
export function isDiscardTargetKind(value: unknown): value is DiscardTargetKind {
  return (
    value === 'RegularFile' ||
    value === 'Symlink' ||
    value === 'Directory' ||
    value === 'Missing'
  );
}

/** 判定未知值是否为合法 IgnoreRuleMode */
export function isIgnoreRuleMode(value: unknown): value is IgnoreRuleMode {
  return value === 'ExactPath' || value === 'Extension' || value === 'Directory';
}

const APPLY_HUNK_ALLOWED_KEYS = new Set([
  'repoId',
  'repoPath',
  'basis',
  'action',
  'hunkIndex',
  'hunkId',
  'sourceFingerprint',
  'ignoreWhitespace',
  'operationId',
  'expectedStateVersion',
  'expectedIndexVersion',
]);

const PREPARE_DISCARD_FILES_ALLOWED_KEYS = new Set(['repoId', 'paths']);

const DISCARD_FILES_ALLOWED_KEYS = new Set([
  'repoId',
  'paths',
  'expectedTargets',
  'operationId',
  'expectedStateVersion',
  'expectedIndexVersion',
]);

const DISCARD_EXPECTED_TARGET_ALLOWED_KEYS = new Set([
  'repoPath',
  'kind',
  'contentSha256',
  'byteLen',
  'identityToken',
  'directoryEntries',
  'preparationToken',
]);

const APPEND_GITIGNORE_ALLOWED_KEYS = new Set([
  'repoId',
  'repoPath',
  'mode',
  'expectedIsDirectory',
  'expectedRule',
  'operationId',
  'expectedStateVersion',
  'expectedIndexVersion',
]);

const UTF8_ENCODER = new TextEncoder();

/** 无损解码 `repoPath`（含 `gitraw:` 与 `gitraw:lit:`）为原始字节数组，与 Rust `path_codec.rs` 严格对称（P2-03） */
function decodeRepoPathBytes(
  value: string,
  fieldName: string,
  errors: string[],
): Uint8Array | null {
  if (value.startsWith('gitraw:lit:')) {
    const literal = value.slice('gitraw:lit:'.length);
    if (literal.length === 0) {
      errors.push(`${fieldName} 的 gitraw:lit: 编码不能为空。`);
      return null;
    }
    return UTF8_ENCODER.encode(literal);
  }
  if (value.startsWith('gitraw:')) {
    const hex = value.slice('gitraw:'.length);
    if (hex.length === 0 || hex.length % 2 !== 0 || !/^[0-9a-fA-F]+$/.test(hex)) {
      errors.push(`${fieldName} 的 gitraw: 十六进制路径编码格式非法。`);
      return null;
    }
    const bytes = new Uint8Array(hex.length / 2);
    for (let i = 0; i < bytes.length; i += 1) {
      bytes[i] = Number.parseInt(hex.slice(i * 2, i * 2 + 2), 16);
    }
    return bytes;
  }
  return UTF8_ENCODER.encode(value);
}

function bytesEqualAsciiIgnoreCase(
  bytes: Uint8Array,
  start: number,
  end: number,
  targetLowerAscii: string,
): boolean {
  if (end - start !== targetLowerAscii.length) {
    return false;
  }
  for (let i = 0; i < targetLowerAscii.length; i += 1) {
    let b = bytes[start + i];
    if (b >= 0x41 && b <= 0x5a) {
      b += 0x20;
    }
    if (b !== targetLowerAscii.charCodeAt(i)) {
      return false;
    }
  }
  return true;
}

function bytesToHexKey(bytes: Uint8Array): string {
  let out = '';
  for (let i = 0; i < bytes.length; i += 1) {
    out += bytes[i].toString(16).padStart(2, '0');
  }
  return out;
}

function isStrictAncestorBytes(
  ancestor: Uint8Array,
  descendant: Uint8Array,
): boolean {
  if (descendant.length <= ancestor.length || descendant[ancestor.length] !== 0x2f) {
    return false;
  }
  for (let i = 0; i < ancestor.length; i += 1) {
    if (descendant[i] !== ancestor[i]) {
      return false;
    }
  }
  return true;
}

/** 按目标平台规范化路径分隔符并编码为十六进制键（Windows 将 `\` 归一为 `/`，POSIX 保留 `\`，P2-R6-02） */
function normalizeOverlapBytesAndHex(
  bytes: Uint8Array,
  pathPlatform: PathValidationPlatform,
): { normalized: Uint8Array; hexKey: string } {
  if (pathPlatform !== 'windows') {
    return { normalized: bytes, hexKey: bytesToHexKey(bytes) };
  }
  const normalized = new Uint8Array(bytes.length);
  for (let i = 0; i < bytes.length; i += 1) {
    normalized[i] = bytes[i] === 0x5c ? 0x2f : bytes[i];
  }
  return { normalized, hexKey: bytesToHexKey(normalized) };
}

/** 使用路径前缀集合以 O(总字节数) 线性复杂度检测重叠父子路径，消除 65,536 路径下的 O(N²) 卡顿（P2-R6-02） */
function hasOverlappingRepoPaths(
  dedupedPaths: Uint8Array[],
  pathPlatform: PathValidationPlatform,
): boolean {
  if (dedupedPaths.length < 2) {
    return false;
  }
  const normalizedList = dedupedPaths.map((bytes) =>
    normalizeOverlapBytesAndHex(bytes, pathPlatform),
  );
  const pathSet = new Set<string>();
  for (let i = 0; i < normalizedList.length; i += 1) {
    pathSet.add(normalizedList[i].hexKey);
  }
  for (let i = 0; i < normalizedList.length; i += 1) {
    const { normalized, hexKey } = normalizedList[i];
    for (let pos = 0; pos < normalized.length; pos += 1) {
      if (normalized[pos] === 0x2f) {
        if (pathSet.has(hexKey.slice(0, pos * 2))) {
          return true;
        }
      }
    }
  }
  return false;
}

/** 校验 `.gitignore` 规则文本：允许文件名中的合法字面制表符 TAB（`\t`），拒绝空串、NUL、CR、LF 与其余控制字符（P1-R6-11） */
function validateExpectedGitignoreRuleField(
  value: unknown,
  fieldName: string,
  errors: string[],
): void {
  if (typeof value !== 'string') {
    errors.push(`${fieldName} 为必填预期规则原文，不得省略或为 null。`);
    return;
  }
  if (value.trim().length === 0) {
    errors.push(`${fieldName} 不能为空。`);
    return;
  }
  if (value.includes('\0')) {
    errors.push(`${fieldName} 不得包含 NUL 字节。`);
  }
  if (value.includes('\n') || value.includes('\r')) {
    errors.push(`${fieldName} 不得包含换行符。`);
  }
  // 允许 \t (0x09)，拒绝其余 C0/C1 控制字符
  if (/[\u0000-\u0008\u000A-\u001F\u007F-\u009F]/.test(value)) {
    errors.push(`${fieldName} 不得包含除制表符（TAB）外的控制字符。`);
  }
}

/** 按平台规则校验仓内相对路径解码后的字节级词法安全性（POSIX 保留字面 `\`；Windows 拦截 `\` 分隔符穿越与盘符，P2-03 / P1-R5-05） */
function validateAndDecodeRepoPathField(
  value: unknown,
  fieldName: string,
  errors: string[],
  pathPlatform: PathValidationPlatform,
): Uint8Array | null {
  if (typeof value !== 'string' || value.length === 0) {
    errors.push(`${fieldName} 必须为非空仓内相对路径字符串。`);
    return null;
  }
  if (value.includes('\0')) {
    errors.push(`${fieldName} 不得包含 NUL 字节。`);
    return null;
  }

  const decoded = decodeRepoPathBytes(value, fieldName, errors);
  if (!decoded) {
    return null;
  }
  if (decoded.length === 0) {
    errors.push(`${fieldName} 解码后的路径不能为空。`);
    return null;
  }
  for (let i = 0; i < decoded.length; i += 1) {
    if (decoded[i] === 0x00) {
      errors.push(`${fieldName} 不得包含 NUL 字节。`);
      return null;
    }
  }
  const isWindows = pathPlatform === 'windows';
  if (decoded[0] === 0x2f || (isWindows && decoded[0] === 0x5c)) {
    errors.push(`${fieldName} 必须为仓库内相对路径，禁止绝对路径。`);
    return null;
  }
  const firstIsAlpha =
    (decoded[0] >= 0x41 && decoded[0] <= 0x5a) ||
    (decoded[0] >= 0x61 && decoded[0] <= 0x7a);
  if (isWindows && decoded.length >= 2 && firstIsAlpha && decoded[1] === 0x3a) {
    errors.push(`${fieldName} 不得包含盘符前缀。`);
    return null;
  }

  // 全平台：按 `/` 切分检查空段、`.`、`..` 与 `.git`
  let segStart = 0;
  for (let i = 0; i <= decoded.length; i += 1) {
    if (i === decoded.length || decoded[i] === 0x2f) {
      const segLen = i - segStart;
      if (
        segLen === 0 ||
        (segLen === 1 && decoded[segStart] === 0x2e) ||
        (segLen === 2 &&
          decoded[segStart] === 0x2e &&
          decoded[segStart + 1] === 0x2e)
      ) {
        errors.push(`${fieldName} 包含非法路径段或父目录穿越（..）。`);
        return null;
      }
      if (bytesEqualAsciiIgnoreCase(decoded, segStart, i, '.git')) {
        errors.push(`${fieldName} 禁止指向 .git 管理目录。`);
        return null;
      }
      segStart = i + 1;
    }
  }

  // 仅 Windows：按 `/` 或 `\` 切分防御 Windows 反斜杠形式的空段、`.`、`..` 与 `.git`
  if (isWindows) {
    segStart = 0;
    for (let i = 0; i <= decoded.length; i += 1) {
      if (i === decoded.length || decoded[i] === 0x2f || decoded[i] === 0x5c) {
        const segLen = i - segStart;
        if (
          segLen === 0 ||
          (segLen === 1 && decoded[segStart] === 0x2e) ||
          (segLen === 2 &&
            decoded[segStart] === 0x2e &&
            decoded[segStart + 1] === 0x2e)
        ) {
          errors.push(`${fieldName} 禁止包含父目录穿越（..）或空路径段。`);
          return null;
        }
        if (bytesEqualAsciiIgnoreCase(decoded, segStart, i, '.git')) {
          errors.push(`${fieldName} 禁止指向 .git 管理目录。`);
          return null;
        }
        segStart = i + 1;
      }
    }
  }

  return decoded;
}

export function validateRepoPathField(
  value: unknown,
  fieldName: string,
  errors: string[],
  pathPlatform: PathValidationPlatform,
): void {
  validateAndDecodeRepoPathField(value, fieldName, errors, pathPlatform);
}

/** 校验 Hunk 局部写请求参数（含基准与动作合法组合及忽略空白禁写） */
export function validateApplyHunkRequest(
  request: unknown,
  options?: M12ValidationOptions,
): M11ValidationResult {
  const pathPlatform = options?.pathPlatform ?? detectHostPathPlatform();
  const errors: string[] = [];
  if (!isPlainObject(request)) {
    return { ok: false, errors: ['ApplyHunkRequest 必须为普通对象。'] };
  }

  validateAllowedKeys(request, APPLY_HUNK_ALLOWED_KEYS, 'ApplyHunkRequest', errors);
  validateRequiredNonEmptyField(request.repoId, 'repoId', errors);
  validateRepoPathField(request.repoPath, 'repoPath', errors, pathPlatform);

  const basis = request.basis;
  const action = request.action;
  if (basis !== 'Unstaged' && basis !== 'Staged' && basis !== 'Commit') {
    errors.push('basis 必须为 Unstaged、Staged 或 Commit。');
  }
  if (!isHunkAction(action)) {
    errors.push('action 必须为 Stage、Unstage 或 Discard。');
  }
  if (basis === 'Commit') {
    errors.push('Commit 历史只读基准不支持执行 Hunk 局部写入操作。');
  } else if (basis === 'Unstaged' && action === 'Unstage') {
    errors.push('Unstaged 基准仅允许执行 Stage 或 Discard，禁止执行 Unstage。');
  } else if (basis === 'Staged' && (action === 'Stage' || action === 'Discard')) {
    errors.push('Staged 基准仅允许执行 Unstage，禁止执行 Stage 或 Discard。');
  }

  validateU32Field(request.hunkIndex, 'hunkIndex', errors, 0);
  if (request.hunkId !== undefined && request.hunkId !== null) {
    validateRequiredNonEmptyField(request.hunkId, 'hunkId', errors);
    if (
      typeof request.hunkId === 'string' &&
      typeof request.hunkIndex === 'number' &&
      Number.isSafeInteger(request.hunkIndex) &&
      request.hunkId !== `hunk-${request.hunkIndex}`
    ) {
      errors.push(
        `hunkId（"${request.hunkId}"）与 hunkIndex（${request.hunkIndex}）不一致。`,
      );
    }
  }

  validateRequiredNonEmptyField(
    request.sourceFingerprint,
    'sourceFingerprint',
    errors,
  );
  if (typeof request.ignoreWhitespace !== 'boolean') {
    errors.push('ignoreWhitespace 必须为布尔值。');
  } else if (request.ignoreWhitespace) {
    errors.push(
      '开启忽略空白（Ignore Whitespace）时禁止执行 Hunk 局部写入，请关闭忽略空白后重试。',
    );
  }

  validateRequiredNonEmptyField(request.operationId, 'operationId', errors);
  validateExpectedStateVersionField(
    request.expectedStateVersion,
    'expectedStateVersion',
    errors,
  );
  validateExpectedStateVersionField(
    request.expectedIndexVersion,
    'expectedIndexVersion',
    errors,
  );

  return { ok: errors.length === 0, errors };
}

const U64_MAX_DECIMAL = '18446744073709551615';

/** 校验单个十进制整数段是否为合法无符号 u64（严格与 Rust `str::parse::<u64>()` 上限对齐，P2-R3-01） */
function isValidU64DecimalSegment(segment: string): boolean {
  if (!/^\d+$/.test(segment)) {
    return false;
  }
  const trimmed = segment.replace(/^0+/, '') || '0';
  if (trimmed.length > U64_MAX_DECIMAL.length) {
    return false;
  }
  if (trimmed.length === U64_MAX_DECIMAL.length && trimmed > U64_MAX_DECIMAL) {
    return false;
  }
  return true;
}

/** 校验 `<volume>:<high>:<low>` 节点身份令牌三段均为合法 u64 十进制整数（P2-R3-01） */
function isValidIdentityToken(raw: string): boolean {
  const parts = raw.split(':');
  if (parts.length !== 3) {
    return false;
  }
  return parts.every(isValidU64DecimalSegment);
}

/** 校验必填准备代次凭据 `prep-<32位十六进制nonce>-<正u64>-<正u64>`（与 Rust 严格对称，P1-R5-03 / P1-R7-01） */
function isValidPreparationToken(raw: string): boolean {
  if (!raw.startsWith('prep-')) {
    return false;
  }
  const parts = raw.slice('prep-'.length).split('-');
  if (parts.length !== 3) {
    return false;
  }
  if (!/^[0-9a-fA-F]{32}$/.test(parts[0])) {
    return false;
  }
  return [parts[1], parts[2]].every((seg) => {
    if (!isValidU64DecimalSegment(seg)) {
      return false;
    }
    const trimmed = seg.replace(/^0+/, '');
    return trimmed.length > 0;
  });
}

/** 校验文件 Discard 只读预览/准备请求参数（含路径词法安全与重叠父子路径拦截，P1-R3-05 / P1-R5-05） */
export function validatePrepareDiscardFilesRequest(
  request: unknown,
  options?: M12ValidationOptions,
): M11ValidationResult {
  const pathPlatform = options?.pathPlatform ?? detectHostPathPlatform();
  const errors: string[] = [];
  if (!isPlainObject(request)) {
    return {
      ok: false,
      errors: ['PrepareDiscardFilesRequest 必须为普通对象。'],
    };
  }

  validateAllowedKeys(
    request,
    PREPARE_DISCARD_FILES_ALLOWED_KEYS,
    'PrepareDiscardFilesRequest',
    errors,
  );
  validateRequiredNonEmptyField(request.repoId, 'repoId', errors);

  const dedupedPaths: Uint8Array[] = [];
  const requestedKeys = new Set<string>();
  if (!Array.isArray(request.paths) || request.paths.length === 0) {
    errors.push('paths 必须为非空仓内相对路径数组。');
  } else {
    request.paths.forEach((item, idx) => {
      const decoded = validateAndDecodeRepoPathField(
        item,
        `paths[${idx}]`,
        errors,
        pathPlatform,
      );
      if (decoded) {
        const key = bytesToHexKey(decoded);
        if (!requestedKeys.has(key)) {
          requestedKeys.add(key);
          dedupedPaths.push(decoded);
        }
      }
    });

    if (hasOverlappingRepoPaths(dedupedPaths, pathPlatform)) {
      errors.push('paths 包含重叠的父子路径，请去重后再执行 Discard 预览。');
    }
  }

  return { ok: errors.length === 0, errors };
}

/** 校验工作区文件 Discard 请求参数（含重叠父子路径拦截与确认目标锚点校验） */
export function validateDiscardFilesRequest(
  request: unknown,
  options?: M12ValidationOptions,
): M11ValidationResult {
  const pathPlatform = options?.pathPlatform ?? detectHostPathPlatform();
  const errors: string[] = [];
  if (!isPlainObject(request)) {
    return { ok: false, errors: ['DiscardFilesRequest 必须为普通对象。'] };
  }

  validateAllowedKeys(
    request,
    DISCARD_FILES_ALLOWED_KEYS,
    'DiscardFilesRequest',
    errors,
  );
  validateRequiredNonEmptyField(request.repoId, 'repoId', errors);

  const dedupedPaths: Uint8Array[] = [];
  const requestedKeys = new Set<string>();
  if (!Array.isArray(request.paths) || request.paths.length === 0) {
    errors.push('paths 必须为非空仓内相对路径数组。');
  } else {
    request.paths.forEach((item, idx) => {
      const decoded = validateAndDecodeRepoPathField(
        item,
        `paths[${idx}]`,
        errors,
        pathPlatform,
      );
      if (decoded) {
        const key = bytesToHexKey(decoded);
        if (!requestedKeys.has(key)) {
          requestedKeys.add(key);
          dedupedPaths.push(decoded);
        }
      }
    });

    // P1-05 / P2-R6-02：以线性前缀集合预先拒绝重叠的父子路径（例如同时选择 dir 与 dir/a）
    if (hasOverlappingRepoPaths(dedupedPaths, pathPlatform)) {
      errors.push('paths 包含重叠的父子路径，请去重后再执行 Discard。');
    }
  }

  if (!Array.isArray(request.expectedTargets) || request.expectedTargets.length === 0) {
    errors.push('expectedTargets 为必填确认锚点数组，不得省略、为 null 或为空数组。');
  } else {
    const seenTargetKeys = new Set<string>();
    request.expectedTargets.forEach((entry, idx) => {
      const prefix = `expectedTargets[${idx}]`;
      if (!isPlainObject(entry)) {
        errors.push(`${prefix} 必须为普通对象。`);
        return;
      }
      validateAllowedKeys(
        entry,
        DISCARD_EXPECTED_TARGET_ALLOWED_KEYS,
        prefix,
        errors,
      );
      const decoded = validateAndDecodeRepoPathField(
        entry.repoPath,
        `${prefix}.repoPath`,
        errors,
        pathPlatform,
      );
      if (decoded) {
        const key = bytesToHexKey(decoded);
        if (!requestedKeys.has(key)) {
          errors.push(`${prefix}.repoPath 不在本次请求的 paths 列表中。`);
        }
        if (seenTargetKeys.has(key)) {
          errors.push(`${prefix}.repoPath 在 expectedTargets 中重复出现。`);
        } else {
          seenTargetKeys.add(key);
        }
      }
      if (
        entry.preparationToken === undefined ||
        entry.preparationToken === null
      ) {
        errors.push(
          `${prefix}.preparationToken 为必填准备代次凭据，不得省略或为 null。`,
        );
      } else {
        validateRequiredNonEmptyField(
          entry.preparationToken,
          `${prefix}.preparationToken`,
          errors,
        );
        if (
          typeof entry.preparationToken === 'string' &&
          !isValidPreparationToken(entry.preparationToken)
        ) {
          errors.push(
            `${prefix}.preparationToken 必须符合 prep-<32位十六进制nonce>-<会话代次>-<准备代次> 格式。`,
          );
        }
      }
      if (!isDiscardTargetKind(entry.kind)) {
        errors.push(
          `${prefix}.kind 必须为 RegularFile、Symlink、Directory 或 Missing。`,
        );
        return;
      }

      const hasFp = entry.contentSha256 !== undefined && entry.contentSha256 !== null;
      const hasByteLen = entry.byteLen !== undefined && entry.byteLen !== null;
      const hasIdTok =
        entry.identityToken !== undefined && entry.identityToken !== null;
      const hasDirEntries =
        entry.directoryEntries !== undefined && entry.directoryEntries !== null;

      if (entry.kind === 'Missing') {
        if (hasFp || hasByteLen || hasIdTok || hasDirEntries) {
          errors.push(
            `${prefix} 为 Missing 时不得同时携带内容指纹、长度、节点身份或目录成员清单。`,
          );
        }
        return;
      }

      // 非 Missing：contentSha256 与 identityToken 必须必填
      if (!hasFp) {
        errors.push(`${prefix}.contentSha256 为必填完整内容哈希，不得省略或为 null。`);
      } else if (
        typeof entry.contentSha256 !== 'string' ||
        !/^sha256:[0-9a-fA-F]{64}$/.test(entry.contentSha256)
      ) {
        errors.push(
          `${prefix}.contentSha256 必须为 sha256:<64位十六进制> 格式。`,
        );
      }

      if (!hasIdTok) {
        errors.push(`${prefix}.identityToken 为必填节点身份锚点，不得省略或为 null。`);
      } else {
        validateRequiredNonEmptyField(
          entry.identityToken,
          `${prefix}.identityToken`,
          errors,
        );
        if (
          typeof entry.identityToken === 'string' &&
          !isValidIdentityToken(entry.identityToken)
        ) {
          errors.push(
            `${prefix}.identityToken 必须为 <volume>:<high>:<low> 三段合法无符号 u64 整数格式。`,
          );
        }
      }

      if (entry.kind === 'RegularFile' || entry.kind === 'Symlink') {
        if (!hasByteLen) {
          errors.push(
            `${prefix}.byteLen 在 RegularFile/Symlink 目标下为必填字段，不得省略或为 null。`,
          );
        } else if (
          typeof entry.byteLen !== 'number' ||
          !Number.isSafeInteger(entry.byteLen) ||
          entry.byteLen < 0
        ) {
          errors.push(`${prefix}.byteLen 必须为非负安全整数。`);
        }
        if (hasDirEntries) {
          errors.push(
            `${prefix}.directoryEntries 仅允许在 kind=Directory 时提供。`,
          );
        }
      } else if (entry.kind === 'Directory') {
        if (hasByteLen) {
          errors.push(`${prefix}.byteLen 在 Directory 目标下不得提供。`);
        }
        if (!hasDirEntries) {
          errors.push(
            `${prefix}.directoryEntries 在 Directory 目标下为必填完整成员清单，不得省略或为 null。`,
          );
        } else if (!Array.isArray(entry.directoryEntries)) {
          errors.push(`${prefix}.directoryEntries 必须为字符串数组。`);
        } else if (entry.directoryEntries.length === 0) {
          errors.push(
            `${prefix}.directoryEntries 不能为空数组（空目录不在 Git 可见状态范围内）。`,
          );
        } else {
          const seenChildren = new Set<string>();
          entry.directoryEntries.forEach((child, cIdx) => {
            const childDecoded = validateAndDecodeRepoPathField(
              child,
              `${prefix}.directoryEntries[${cIdx}]`,
              errors,
              pathPlatform,
            );
            if (decoded && childDecoded) {
              if (!isStrictAncestorBytes(decoded, childDecoded)) {
                errors.push(
                  `${prefix}.directoryEntries[${cIdx}] 不位于目标目录内部。`,
                );
              }
              const childKey = bytesToHexKey(childDecoded);
              if (seenChildren.has(childKey)) {
                errors.push(
                  `${prefix}.directoryEntries[${cIdx}] 存在重复成员路径。`,
                );
              } else {
                seenChildren.add(childKey);
              }
            }
          });
        }
      }
    });

    if (requestedKeys.size > 0 && seenTargetKeys.size !== requestedKeys.size) {
      errors.push('expectedTargets 必须完整覆盖请求中的所有待 Discard 路径。');
    }
  }

  validateRequiredNonEmptyField(request.operationId, 'operationId', errors);
  validateExpectedStateVersionField(
    request.expectedStateVersion,
    'expectedStateVersion',
    errors,
  );
  validateExpectedStateVersionField(
    request.expectedIndexVersion,
    'expectedIndexVersion',
    errors,
  );

  return { ok: errors.length === 0, errors };
}

/** 校验追加 `.gitignore` 规则请求参数（强制 expectedIsDirectory 与 expectedRule 必填，P1-08 / P1-R5-05） */
export function validateAppendGitignoreRequest(
  request: unknown,
  options?: M12ValidationOptions,
): M11ValidationResult {
  const pathPlatform = options?.pathPlatform ?? detectHostPathPlatform();
  const errors: string[] = [];
  if (!isPlainObject(request)) {
    return { ok: false, errors: ['AppendGitignoreRequest 必须为普通对象。'] };
  }

  validateAllowedKeys(
    request,
    APPEND_GITIGNORE_ALLOWED_KEYS,
    'AppendGitignoreRequest',
    errors,
  );
  validateRequiredNonEmptyField(request.repoId, 'repoId', errors);
  validateRepoPathField(request.repoPath, 'repoPath', errors, pathPlatform);
  if (!isIgnoreRuleMode(request.mode)) {
    errors.push('mode 必须为 ExactPath、Extension 或 Directory。');
  }
  if (typeof request.expectedIsDirectory !== 'boolean') {
    errors.push('expectedIsDirectory 为必填布尔字段，不得省略或为 null。');
  } else if (
    request.mode === 'Extension' &&
    request.expectedIsDirectory === true
  ) {
    errors.push('目录不支持按扩展名忽略，请改用精确路径或目录忽略规则。');
  }
  validateExpectedGitignoreRuleField(
    request.expectedRule,
    'expectedRule',
    errors,
  );

  validateRequiredNonEmptyField(request.operationId, 'operationId', errors);
  validateExpectedStateVersionField(
    request.expectedStateVersion,
    'expectedStateVersion',
    errors,
  );
  validateExpectedStateVersionField(
    request.expectedIndexVersion,
    'expectedIndexVersion',
    errors,
  );

  return { ok: errors.length === 0, errors };
}
