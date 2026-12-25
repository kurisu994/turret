import {
  type BranchNameValidationResult,
  type BranchStartPointValidationResult,
  type BranchDropdownItem,
  type BranchStartPointDraft,
  CUSTOM_START_POINT_SENTINEL,
} from './Branch.types';

function hasControlChar(value: string): boolean {
  for (let i = 0; i < value.length; i += 1) {
    const code = value.charCodeAt(i);
    if (code <= 0x1f || code === 0x7f) {
      return true;
    }
  }
  return false;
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
  if (/\s/.test(rawName)) {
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

/** 校验新建分支的可选起点引用（留空时返回 normalized: null，拒绝空白/控制字符与以 '-' 开头注入） */
export function validateBranchStartPoint(
  rawStartPoint: string | null | undefined,
): BranchStartPointValidationResult {
  if (rawStartPoint === null || rawStartPoint === undefined) {
    return { valid: true, normalized: null, error: null };
  }
  if (rawStartPoint.trim().length === 0) {
    return { valid: true, normalized: null, error: null };
  }
  if (hasControlChar(rawStartPoint) || /\s/.test(rawStartPoint)) {
    return {
      valid: false,
      normalized: null,
      error: '起点引用不能包含空格或控制字符。',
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
 * 解析新建分支对话框预填起点的初始草稿状态（修复 C-R1-P1-02）：
 * - 优先精确匹配本地分支完整引用 `branch.fullName`（`refs/heads/...`）；
 * - 若调用方传入短名（不以 `refs/` 开头）且匹配本地分支，映射到对应完整引用 `branch.fullName`，
 *   使合法分支名 `__custom__`（`refs/heads/__custom__`）与 `CUSTOM_START_POINT_SENTINEL` 彻底分离；
 * - 其余情况（如标签 `refs/tags/...`、远端引用或提交 SHA）切至自定义起点哨兵。
 */
export function resolveInitialStartPointDraft(
  prefillStartPoint: string | null | undefined,
  localBranches: readonly BranchDropdownItem[],
): BranchStartPointDraft {
  if (
    prefillStartPoint === null ||
    prefillStartPoint === undefined ||
    prefillStartPoint.trim().length === 0
  ) {
    return { startPointSelect: '', customStartPoint: '' };
  }
  const trimmed = prefillStartPoint.trim();
  const byFullName = localBranches.find(
    (branch) => branch.fullName === trimmed,
  );
  if (byFullName !== undefined) {
    return {
      startPointSelect: byFullName.fullName,
      customStartPoint: '',
    };
  }
  if (!trimmed.startsWith('refs/')) {
    const byShortName = localBranches.find(
      (branch) => branch.shortName === trimmed,
    );
    if (byShortName !== undefined) {
      return {
        startPointSelect: byShortName.fullName,
        customStartPoint: '',
      };
    }
  }
  return {
    startPointSelect: CUSTOM_START_POINT_SENTINEL,
    customStartPoint: trimmed,
  };
}
