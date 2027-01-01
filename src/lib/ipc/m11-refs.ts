// 引用树、分支 DTO 与分支写操作请求校验

import type { RepoSnapshot } from './models';
import type { M11ValidationResult } from './validation';
import {
  hasWhitespaceOrControlChar,
  isPlainObject,
  validateExpectedStateVersionField,
  validateOptionalGitArgField,
  validateRequiredGitArgField,
  validateRequiredNonEmptyField,
} from './validation';

/** Git 引用类别常量 */
export const REF_KINDS = ['LocalBranch', 'RemoteBranch', 'Tag'] as const;

/** Git 引用类别类型 */
export type RefKind = (typeof REF_KINDS)[number];

/** 引用选中意图常量（区分仅浏览历史与真实检出） */
export const REF_SELECTION_INTENTS = ['BrowseHistory', 'Checkout'] as const;

/** 引用选中意图类型 */
export type RefSelectionIntent = (typeof REF_SELECTION_INTENTS)[number];

/** 分支相对上游的领先/落后统计 */
export interface RefAheadBehind {
  ahead: number;
  behind: number;
  diverged: boolean;
}

/** 单个引用条目 */
export interface RefEntry {
  fullName: string;
  shortName: string;
  kind: RefKind;
  targetOid: string;
  isHead: boolean;
  upstreamFullName: string | null;
  aheadBehind: RefAheadBehind | null;
  remoteName: string | null;
  /** 远端直接引用经有效 fetch refspec 唯一映射出的可跟踪远端源分支短名（如 release/HEAD，向后兼容可选字段，R3-P2-01） */
  trackableBranchName?: string | null;
}

/** 查询仓库引用树请求 */
export interface ListRefsRequest {
  repoId: string;
}

/** 仓库引用树快照 */
export interface RefTreeSnapshot {
  repoId: string;
  stateVersion: number;
  headRef: string | null;
  headOid: string | null;
  dirty: boolean;
  lastFetchTimestampMs: number | null;
  localBranches: RefEntry[];
  remoteBranches: RefEntry[];
  tags: RefEntry[];
}

/** 创建分支请求 */
export interface BranchCreateRequest {
  repoId: string;
  name: string;
  startPoint: string | null;
  checkoutAfterCreate: boolean;
  /** 是否将 startPoint 作为远端跟踪分支并建立本地 upstream 跟踪关系（可选，缺省按 false 处理） */
  trackUpstream?: boolean;
  operationId: string;
  expectedStateVersion: number;
}

/** 重命名分支请求 */
export interface BranchRenameRequest {
  repoId: string;
  oldName: string;
  newName: string;
  operationId: string;
  expectedStateVersion: number;
}

/** 删除分支请求 */
export interface BranchDeleteRequest {
  repoId: string;
  name: string;
  force: boolean;
  operationId: string;
  expectedStateVersion: number;
  /** 可选的确认目标提交 OID（40/64 位十六进制）；提供时后端在写锁内以原子比较更新保护该引用 */
  expectedOid?: string | null;
}

/** 检出引用请求 */
export interface CheckoutRefRequest {
  repoId: string;
  targetRef: string;
  intent: RefSelectionIntent;
  operationId: string;
  expectedStateVersion: number;
  /** 可选的确认目标提交 OID（40/64 位十六进制非全零）；提供时写锁内复核解析提交 OID 严格一致 */
  expectedTargetOid?: string | null;
}

/** 合并分支请求 */
export interface MergeBranchRequest {
  repoId: string;
  sourceRef: string;
  noFastForward: boolean;
  operationId: string;
  expectedStateVersion: number;
}

/** 变基分支请求 */
export interface RebaseBranchRequest {
  repoId: string;
  ontoRef: string;
  operationId: string;
  expectedStateVersion: number;
}

/** 分支写操作统一响应 */
export interface BranchOperationResponse {
  operationId: string;
  snapshot: RepoSnapshot;
  refs: RefTreeSnapshot;
}

const REF_KIND_SET: ReadonlySet<string> = new Set(REF_KINDS);
const REF_SELECTION_INTENT_SET: ReadonlySet<string> = new Set(
  REF_SELECTION_INTENTS,
);

/** 判定给定值是否为合法的 RefKind */
export function isRefKind(value: unknown): value is RefKind {
  return typeof value === 'string' && REF_KIND_SET.has(value);
}

/** 判定给定值是否为合法的 RefSelectionIntent */
export function isRefSelectionIntent(
  value: unknown,
): value is RefSelectionIntent {
  return typeof value === 'string' && REF_SELECTION_INTENT_SET.has(value);
}

/**
 * 校验检出引用请求参数（P2-10 & P1-09）：
 * - 仅允许 `intent === 'Checkout'`，严格拒绝 `BrowseHistory` 进入写命令；
 * - 校验必填字段与 `expectedStateVersion` 安全边界。
 */
export function validateCheckoutRefRequest(
  request: CheckoutRefRequest,
): M11ValidationResult {
  const errors: string[] = [];
  if (!isPlainObject(request)) {
    return { ok: false, errors: ['CheckoutRefRequest 必须为普通对象。'] };
  }

  validateRequiredNonEmptyField(request.repoId, 'repoId', errors);
  validateRequiredGitArgField(request.targetRef, 'targetRef', errors);
  if (!isRefSelectionIntent(request.intent)) {
    errors.push(`intent 必须为 ${REF_SELECTION_INTENTS.join(' / ')} 之一。`);
  } else if (request.intent !== 'Checkout') {
    errors.push(
      'CheckoutRefRequest 仅允许 intent 为 "Checkout"，禁止将只读意图 "BrowseHistory" 传入检出写命令。',
    );
  }
  validateRequiredNonEmptyField(request.operationId, 'operationId', errors);
  validateExpectedStateVersionField(
    request.expectedStateVersion,
    'expectedStateVersion',
    errors,
  );
  const isTagRef =
    typeof request.targetRef === 'string' &&
    request.targetRef.startsWith('refs/tags/');
  if (
    isTagRef &&
    (request.expectedTargetOid === undefined ||
      request.expectedTargetOid === null)
  ) {
    errors.push(
      '检出标签必须提供确认时最终解引用的 expectedTargetOid，以防标签改指后检出非预期提交。',
    );
  }
  if (
    request.expectedTargetOid !== undefined &&
    request.expectedTargetOid !== null
  ) {
    const rawOid = request.expectedTargetOid;
    if (
      typeof rawOid !== 'string' ||
      rawOid.length === 0 ||
      hasWhitespaceOrControlChar(rawOid) ||
      !BARE_COMMIT_OID_PATTERN.test(rawOid) ||
      /^0+$/.test(rawOid)
    ) {
      errors.push(
        'expectedTargetOid 必须为 40 位或 64 位非全零十六进制完整提交 OID。',
      );
    }
  }

  return { ok: errors.length === 0, errors };
}

const BARE_COMMIT_OID_PATTERN = /^[0-9a-fA-F]{40}([0-9a-fA-F]{24})?$/;
const FORBIDDEN_TRACK_UPSTREAM_CHAR_PATTERN = /[~^?*[\\\x7f]/;

/**
 * 校验启用 `trackUpstream` 时的远端跟踪分支起点纯词法规则（与 Rust `validate_track_upstream_start_point_lexical` 严格同源）：
 * - 拒绝空值/空白/控制字符、以 `-` 开头选项注入、`refs/heads/...`、`refs/tags/...` 及其他非 `refs/remotes/` 命名空间；
 * - 拒绝裸 40/64 位十六进制 OID、单段无斜杠短名、修订表达式（`:` / `..` / `@{` / `~` / `^` / `?` / `*` / `[` / `\` 等）及非法路径段；
 * - 仅拒绝顶层两段 `<remote>/HEAD` 形式；含三段及以上的嵌套 `HEAD`（如 `origin/feature/HEAD`）放行至 Rust 仓库语义层结合真实远端名与 `symbolic-ref` 核验。
 */
export function validateTrackUpstreamStartPointLexical(
  raw: unknown,
  errors: string[],
): void {
  if (typeof raw !== 'string' || raw.trim().length === 0) {
    errors.push('启用 trackUpstream 时必须提供非空的远端分支 startPoint。');
    return;
  }
  if (hasWhitespaceOrControlChar(raw)) {
    errors.push('startPoint 不得包含空白或控制字符。');
    return;
  }
  if (raw.startsWith('-')) {
    errors.push("startPoint 不得以 '-' 开头（防止 Git CLI 选项注入）。");
    return;
  }
  if (raw.startsWith('refs/heads/')) {
    errors.push(`创建本地跟踪分支仅支持远端跟踪分支，拒绝本地分支引用 "${raw}"。`);
    return;
  }
  if (raw.startsWith('refs/tags/')) {
    errors.push(`创建本地跟踪分支仅支持远端跟踪分支，拒绝标签引用 "${raw}"。`);
    return;
  }
  if (raw.startsWith('refs/') && !raw.startsWith('refs/remotes/')) {
    errors.push(
      `创建本地跟踪分支仅支持 refs/remotes/<remote>/<branch> 远端引用，拒绝 "${raw}"。`,
    );
    return;
  }
  if (BARE_COMMIT_OID_PATTERN.test(raw)) {
    errors.push(`创建本地跟踪分支不接受裸提交 OID "${raw}"，请指定具体的远端跟踪分支引用。`);
    return;
  }
  if (
    raw === 'HEAD' ||
    raw === '@' ||
    raw.includes(':') ||
    raw.includes('..') ||
    raw.includes('@{') ||
    raw.includes('//') ||
    raw.startsWith('/') ||
    raw.endsWith('/') ||
    raw.endsWith('.') ||
    FORBIDDEN_TRACK_UPSTREAM_CHAR_PATTERN.test(raw)
  ) {
    errors.push(`创建本地跟踪分支的起点 "${raw}" 不是合法的远端跟踪分支引用。`);
    return;
  }

  const rel = raw.startsWith('refs/remotes/')
    ? raw.slice('refs/remotes/'.length)
    : raw;
  if (!rel.includes('/')) {
    errors.push(
      `创建本地跟踪分支需要合法的远端跟踪分支（如 refs/remotes/origin/main），不接受无远端前缀的引用 "${raw}"。`,
    );
    return;
  }

  const segments = rel.split('/');
  for (const segment of segments) {
    if (
      segment.length === 0 ||
      segment === '.' ||
      segment === '..' ||
      segment.startsWith('.') ||
      segment.endsWith('.lock')
    ) {
      errors.push(`远端跟踪分支引用 "${raw}" 包含非法路径段 "${segment}"。`);
      return;
    }
  }

  if (segments.length === 2 && segments[1] === 'HEAD') {
    errors.push(
      `不允许基于远端 HEAD 符号引用 "${raw}" 创建本地跟踪分支，请选择具体的远端分支。`,
    );
  }
}

/** 校验创建分支请求参数 */
export function validateBranchCreateRequest(
  request: BranchCreateRequest,
): M11ValidationResult {
  const errors: string[] = [];
  if (!isPlainObject(request)) {
    return { ok: false, errors: ['BranchCreateRequest 必须为普通对象。'] };
  }

  validateRequiredNonEmptyField(request.repoId, 'repoId', errors);
  validateRequiredGitArgField(request.name, 'name', errors);
  if (typeof request.checkoutAfterCreate !== 'boolean') {
    errors.push('checkoutAfterCreate 必须为布尔值。');
  }
  if (
    request.trackUpstream !== undefined &&
    typeof request.trackUpstream !== 'boolean'
  ) {
    errors.push('trackUpstream 若指定则必须为布尔值。');
  }
  const trackUpstream = request.trackUpstream === true;
  if (trackUpstream) {
    validateTrackUpstreamStartPointLexical(request.startPoint, errors);
  } else {
    validateOptionalGitArgField(request.startPoint, 'startPoint', errors);
  }
  validateRequiredNonEmptyField(request.operationId, 'operationId', errors);
  validateExpectedStateVersionField(
    request.expectedStateVersion,
    'expectedStateVersion',
    errors,
  );

  return { ok: errors.length === 0, errors };
}

/** 校验重命名分支请求参数 */
export function validateBranchRenameRequest(
  request: BranchRenameRequest,
): M11ValidationResult {
  const errors: string[] = [];
  if (!isPlainObject(request)) {
    return { ok: false, errors: ['BranchRenameRequest 必须为普通对象。'] };
  }

  validateRequiredNonEmptyField(request.repoId, 'repoId', errors);
  validateRequiredGitArgField(request.oldName, 'oldName', errors);
  validateRequiredGitArgField(request.newName, 'newName', errors);
  validateRequiredNonEmptyField(request.operationId, 'operationId', errors);
  validateExpectedStateVersionField(
    request.expectedStateVersion,
    'expectedStateVersion',
    errors,
  );

  return { ok: errors.length === 0, errors };
}

/** 校验删除分支请求参数 */
export function validateBranchDeleteRequest(
  request: BranchDeleteRequest,
): M11ValidationResult {
  const errors: string[] = [];
  if (!isPlainObject(request)) {
    return { ok: false, errors: ['BranchDeleteRequest 必须为普通对象。'] };
  }

  validateRequiredNonEmptyField(request.repoId, 'repoId', errors);
  validateRequiredGitArgField(request.name, 'name', errors);
  if (typeof request.force !== 'boolean') {
    errors.push('force 必须为布尔值。');
  }
  validateRequiredNonEmptyField(request.operationId, 'operationId', errors);
  validateExpectedStateVersionField(
    request.expectedStateVersion,
    'expectedStateVersion',
    errors,
  );
  if (request.expectedOid !== undefined && request.expectedOid !== null) {
    if (
      typeof request.expectedOid !== 'string' ||
      !/^[0-9a-fA-F]{40}([0-9a-fA-F]{24})?$/.test(request.expectedOid)
    ) {
      errors.push('expectedOid 必须为 40 位或 64 位十六进制完整提交 OID。');
    }
  }

  return { ok: errors.length === 0, errors };
}

/** 校验合并分支请求参数 */
export function validateMergeBranchRequest(
  request: MergeBranchRequest,
): M11ValidationResult {
  const errors: string[] = [];
  if (!isPlainObject(request)) {
    return { ok: false, errors: ['MergeBranchRequest 必须为普通对象。'] };
  }

  validateRequiredNonEmptyField(request.repoId, 'repoId', errors);
  validateRequiredGitArgField(request.sourceRef, 'sourceRef', errors);
  if (typeof request.noFastForward !== 'boolean') {
    errors.push('noFastForward 必须为布尔值。');
  }
  validateRequiredNonEmptyField(request.operationId, 'operationId', errors);
  validateExpectedStateVersionField(
    request.expectedStateVersion,
    'expectedStateVersion',
    errors,
  );

  return { ok: errors.length === 0, errors };
}

/** 校验变基分支请求参数 */
export function validateRebaseBranchRequest(
  request: RebaseBranchRequest,
): M11ValidationResult {
  const errors: string[] = [];
  if (!isPlainObject(request)) {
    return { ok: false, errors: ['RebaseBranchRequest 必须为普通对象。'] };
  }

  validateRequiredNonEmptyField(request.repoId, 'repoId', errors);
  validateRequiredGitArgField(request.ontoRef, 'ontoRef', errors);
  validateRequiredNonEmptyField(request.operationId, 'operationId', errors);
  validateExpectedStateVersionField(
    request.expectedStateVersion,
    'expectedStateVersion',
    errors,
  );

  return { ok: errors.length === 0, errors };
}
