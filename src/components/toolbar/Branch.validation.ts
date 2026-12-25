import type { RepoSnapshot } from '$lib/ipc';
import {
  type BranchNameValidationResult,
  type BranchStartPointKind,
  type BranchStartPointValidationResult,
  type BranchDropdownItem,
  type BranchStartPointDraft,
  CUSTOM_START_POINT_SENTINEL,
} from './Branch.types';

const UNICODE_CONTROL_CHAR_PATTERN = /\p{Cc}/u;
/** 匹配任意 Unicode 空白字符或 BOM（\uFEFF），防止 JS trim() 静默裁掉尾部空白/BOM（R3-P1-06） */
const UNICODE_WHITESPACE_OR_BOM_PATTERN = /[\p{White_Space}\uFEFF]/u;

function hasControlChar(value: string): boolean {
  return UNICODE_CONTROL_CHAR_PATTERN.test(value);
}

function hasWhitespaceChar(value: string): boolean {
  return UNICODE_WHITESPACE_OR_BOM_PATTERN.test(value);
}

/**
 * 严格客户端 Git 分支名称合法性校验（与后端 `ipc_m11.rs` `validate_plain_branch_name` 及 `git check-ref-format --branch` 100% 对齐）：
 * - 拒绝空名、空白、控制字符、以 '-' 开头（防 Git 选项注入）、':'、'refs/' 前缀、保留名 HEAD / @；
 * - 拒绝首尾 '/'、尾随 '.'、'..'、'//'、'@{'、禁止字符 (~ ^ ? * [ \) 及以 '.' 开头或 '.lock' 结尾的路径段；
 * - 可选检测是否与当前仓库既有本地分支重名。
 */
export function validateBranchName(
  rawName: string,
  existingLocalBranches?: readonly string[],
): BranchNameValidationResult {
  if (rawName.length === 0 || rawName.trim().length === 0) {
    return {
      valid: false,
      code: 'empty',
      error: '分支名称不能为空。',
    };
  }
  if (hasControlChar(rawName)) {
    return {
      valid: false,
      code: 'control_char',
      error: '分支名称不能包含换行或控制字符。',
    };
  }
  if (hasWhitespaceChar(rawName)) {
    return {
      valid: false,
      code: 'whitespace',
      error: '分支名称不能包含空格或空白字符。',
    };
  }
  if (rawName.startsWith('-')) {
    return {
      valid: false,
      code: 'leading_dash',
      error: '分支名称不能以 "-" 开头（防止 Git 选项注入）。',
    };
  }
  if (rawName.includes(':')) {
    return {
      valid: false,
      code: 'colon',
      error: '分支名称不能包含 ":" 字符。',
    };
  }
  if (rawName.startsWith('refs/')) {
    return {
      valid: false,
      code: 'refs_prefix',
      error: '请输入分支短名，不能以 "refs/" 开头。',
    };
  }
  if (rawName === 'HEAD' || rawName === '@') {
    return {
      valid: false,
      code: 'reserved_name',
      error: `分支名称不能使用 Git 保留名 "${rawName}"。`,
    };
  }
  if (rawName.startsWith('/') || rawName.endsWith('/')) {
    return {
      valid: false,
      code: 'slash_boundary',
      error: '分支名称不能以 "/" 开头或结尾。',
    };
  }
  if (rawName.endsWith('.')) {
    return {
      valid: false,
      code: 'trailing_dot',
      error: '分支名称不能以 "." 结尾。',
    };
  }
  if (rawName.includes('..')) {
    return {
      valid: false,
      code: 'double_dot',
      error: '分支名称不能包含连续点号 ".."。',
    };
  }
  if (rawName.includes('//')) {
    return {
      valid: false,
      code: 'double_slash',
      error: '分支名称不能包含连续斜杠 "//"。',
    };
  }
  if (rawName.includes('@{')) {
    return {
      valid: false,
      code: 'reflog_syntax',
      error: '分支名称不能包含 "@{" 语法序列。',
    };
  }
  if (/[~^?*[\\]/.test(rawName)) {
    return {
      valid: false,
      code: 'forbidden_char',
      error: '分支名称包含 Git 禁止字符（~ ^ ? * [ \\）。',
    };
  }

  const segments = rawName.split('/');
  for (const segment of segments) {
    if (
      segment.length === 0 ||
      segment === '.' ||
      segment === '..' ||
      segment.startsWith('.')
    ) {
      return {
        valid: false,
        code: 'invalid_segment',
        error: `分支路径段 "${segment}" 非法：不能空段或以 "." 开头。`,
      };
    }
    if (segment.endsWith('.lock')) {
      return {
        valid: false,
        code: 'lock_suffix',
        error: '分支名称或路径段不能以 ".lock" 结尾。',
      };
    }
  }

  if (existingLocalBranches !== undefined) {
    for (const existing of existingLocalBranches) {
      if (existing === rawName) {
        return {
          valid: false,
          code: 'already_exists',
          error: `本地已存在同名分支 "${rawName}"。`,
        };
      }
    }
  }

  return { valid: true, code: null, error: null };
}

/**
 * 校验新建分支的可选起点引用（R3-P1-06）：
 * - 留空（null / undefined / 空串 / 仅普通 ASCII 空格）默认当前 HEAD，返回 `normalized: null`；
 * - 必须在原始未裁剪字符串上严格校验，明确拒绝含首尾或内部任意 Unicode 空白（含 \u00A0、\u3000、\uFEFF）、控制字符与以 '-' 开头的起点。
 */
export function validateBranchStartPoint(
  rawStartPoint: string | null | undefined,
): BranchStartPointValidationResult {
  if (rawStartPoint === null || rawStartPoint === undefined || rawStartPoint.length === 0) {
    return { valid: true, normalized: null, error: null };
  }
  if (/^ +$/.test(rawStartPoint)) {
    return { valid: true, normalized: null, error: null };
  }
  if (hasControlChar(rawStartPoint) || hasWhitespaceChar(rawStartPoint)) {
    return {
      valid: false,
      normalized: null,
      error: '起点引用不能包含空格、Unicode 空白或控制字符。',
    };
  }
  if (rawStartPoint.startsWith('-')) {
    return {
      valid: false,
      normalized: null,
      error: '起点引用不能以 "-" 开头（防止 Git 选项注入）。',
    };
  }
  return { valid: true, normalized: rawStartPoint, error: null };
}

/**
 * 解析新建分支对话框预填起点的初始草稿状态（修复 C-R1-P1-02 & P1-01 & R3-P1-06）：
 * - 保留原始未裁剪的 `prefillStartPoint`，绝不在校验前调用 `.trim()`，防止尾部 Unicode 空白被静默裁掉后指向另一条分支；
 * - 当 `startPointKind === 'commit_oid'`（如 F2a 分离头 OID）或 `'remote_tracking'`（F1 远端引用）时，
 *   直接保留为自定义起点哨兵，彻底跳过本地分支短名/全名重映射，避免与 40/64 位 OID 同名的本地分支劫持起点；
 * - 其余 `'auto'` 模式下优先精确匹配本地分支完整引用 `branch.fullName`（`refs/heads/...`），
 *   不以 `refs/` 开头时再按本地分支短名映射到对应完整引用，保持 `__custom__` 与自定义哨兵分离；
 * - 未命中本地分支的引用（如标签、远端引用、提交 SHA 或含非法空白的引用）切至自定义起点哨兵交由校验层显式拒绝。
 */
export function resolveInitialStartPointDraft(
  prefillStartPoint: string | null | undefined,
  localBranches: readonly BranchDropdownItem[],
  startPointKind: BranchStartPointKind = 'auto',
): BranchStartPointDraft {
  if (
    prefillStartPoint === null ||
    prefillStartPoint === undefined ||
    prefillStartPoint.length === 0
  ) {
    return { startPointSelect: '', customStartPoint: '' };
  }
  const raw = prefillStartPoint;
  if (startPointKind === 'commit_oid' || startPointKind === 'remote_tracking') {
    return {
      startPointSelect: CUSTOM_START_POINT_SENTINEL,
      customStartPoint: raw,
    };
  }
  const byFullName = localBranches.find((branch) => branch.fullName === raw);
  if (byFullName !== undefined) {
    return {
      startPointSelect: byFullName.fullName,
      customStartPoint: '',
    };
  }
  if (!raw.startsWith('refs/')) {
    const byShortName = localBranches.find((branch) => branch.shortName === raw);
    if (byShortName !== undefined) {
      return {
        startPointSelect: byShortName.fullName,
        customStartPoint: '',
      };
    }
  }
  return {
    startPointSelect: CUSTOM_START_POINT_SENTINEL,
    customStartPoint: raw,
  };
}

/**
 * 校验 Unborn HEAD 下以不检出模式创建与当前未出生 HEAD 同名分支的冲突（R2-P1-07）：
 * 当仓库处于 Unborn（例如 HEAD 指向未诞生的 `refs/heads/main`）且 `checkoutAfterCreate === false`
 * 且目标分支名与该未出生分支名一致时，直接创建引用会静默将 HEAD 从 Unborn 变为 Normal，
 * 必须提前拦截并引导用户勾选“创建后立即检出该分支”或更换分支名。
 */
export function validateUnbornCheckoutConflict(params: {
  snapshot: RepoSnapshot | null;
  branchName: string;
  checkoutAfterCreate: boolean;
}): { valid: boolean; error: string | null } {
  const { snapshot, branchName, checkoutAfterCreate } = params;
  if (
    snapshot === null ||
    snapshot.headKind !== 'Unborn' ||
    checkoutAfterCreate
  ) {
    return { valid: true, error: null };
  }
  const rawHeadBranch = snapshot.headBranch?.trim() ?? '';
  if (rawHeadBranch.length === 0) {
    return { valid: true, error: null };
  }
  const unbornBranch = rawHeadBranch.startsWith('refs/heads/')
    ? rawHeadBranch.slice('refs/heads/'.length)
    : rawHeadBranch;
  if (branchName === unbornBranch) {
    return {
      valid: false,
      error: `当前仓库处于未出生（Unborn）状态且 HEAD 指向 "${unbornBranch}"；以不检出模式创建同名分支会改变 HEAD 状态，请勾选“创建后立即检出该分支”或更换其他分支名称。`,
    };
  }
  return { valid: true, error: null };
}
