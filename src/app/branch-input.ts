import type { CommandError } from '$lib/ipc';

// 分支写操作部分成功语义、目标 OID 变化识别与本地分支短名校验。

  /** 分支写操作部分成功语义解析结果（C-R1-P1-04 / P1-03） */
  export interface BranchWritePartialOutcome {
    writeSucceeded: boolean;
    needsRecovery: boolean;
    hookFailed: boolean;
    hookName: string | null;
    partialWrite: boolean;
    upstreamConfigFailed: boolean;
    branchCreated: boolean;
    reason: string | null;
  }

  /** 解析后端分支写操作错误详情中的 `writeSucceeded` / `needsRecovery` / `hookFailed` / `partialWrite` 等语义（C-R1-P1-04 / P1-03） */
  export function parseBranchWritePartialOutcome(
    error: CommandError,
  ): BranchWritePartialOutcome {
    if (error.details === null || typeof error.details !== 'object') {
      return {
        writeSucceeded: false,
        needsRecovery: false,
        hookFailed: false,
        hookName: null,
        partialWrite: false,
        upstreamConfigFailed: false,
        branchCreated: false,
        reason: null,
      };
    }
    const writeSucceeded = Reflect.get(error.details, 'writeSucceeded') === true;
    const needsRecovery = Reflect.get(error.details, 'needsRecovery') === true;
    const hookFailed =
      Reflect.get(error.details, 'hookFailed') === true ||
      (writeSucceeded && error.code === 'HookFailed');
    const partialWrite = Reflect.get(error.details, 'partialWrite') === true;
    const upstreamConfigFailed =
      Reflect.get(error.details, 'upstreamConfigFailed') === true;
    const branchCreated =
      Reflect.get(error.details, 'branchCreated') === true ||
      Reflect.get(error.details, 'branchExists') === true;
    const rawHookName: unknown = Reflect.get(error.details, 'hookName');
    const hookName =
      typeof rawHookName === 'string' && rawHookName.trim().length > 0
        ? rawHookName.trim()
        : null;
    const rawReason: unknown = Reflect.get(error.details, 'reason');
    const reason =
      typeof rawReason === 'string' && rawReason.trim().length > 0
        ? rawReason.trim()
        : null;
    return {
      writeSucceeded,
      needsRecovery,
      hookFailed,
      hookName,
      partialWrite,
      upstreamConfigFailed,
      branchCreated,
      reason,
    };
  }

  /** 判断 StaleState 错误是否属于删除目标 OID 变化且要求重新确认（C-R1-P0-02） */
  export function isBranchTargetOidChangedError(error: CommandError): boolean {
    if (error.code !== 'StaleState') {
      return false;
    }
    if (error.details === null || typeof error.details !== 'object') {
      return false;
    }
    return (
      Reflect.get(error.details, 'reason') === 'branch_target_oid_changed' ||
      Reflect.get(error.details, 'requiresReconfirmation') === true
    );
  }

  /** 规范化可选提交 OID（仅合法 40/64 位十六进制返回小写串，否则返回 null） */
  export function normalizeOptionalCommitOid(
    rawOid: string | null | undefined,
  ): string | null {
    if (typeof rawOid !== 'string') {
      return null;
    }
    const trimmed = rawOid.trim();
    if (!/^[0-9a-fA-F]{40}([0-9a-fA-F]{24})?$/.test(trimmed)) {
      return null;
    }
    return trimmed.toLowerCase();
  }

  /** 客户端本地分支短名合法性校验（与 ipc_m11.rs / Branch.svelte 严格一致，供重命名对话框本地校验使用） */
  export function validatePlainBranchNameInput(
    rawName: string,
    existingLocalBranches?: readonly string[],
  ): { valid: boolean; error: string | null } {
    if (rawName.length === 0 || rawName.trim().length === 0) {
      return { valid: false, error: '分支名称不能为空。' };
    }
    if (/\p{Cc}/u.test(rawName)) {
      return { valid: false, error: '分支名称不能包含换行或控制字符。' };
    }
    if (/\p{White_Space}/u.test(rawName)) {
      return { valid: false, error: '分支名称不能包含空格或空白字符。' };
    }
    if (rawName.startsWith('-')) {
      return { valid: false, error: '分支名称不能以 "-" 开头（防止 Git 选项注入）。' };
    }
    if (rawName.includes(':')) {
      return { valid: false, error: '分支名称不能包含 ":" 字符。' };
    }
    if (rawName.startsWith('refs/')) {
      return { valid: false, error: '请输入分支短名，不能以 "refs/" 开头。' };
    }
    if (rawName === 'HEAD' || rawName === '@') {
      return { valid: false, error: `分支名称不能使用 Git 保留名 "${rawName}"。` };
    }
    if (rawName.startsWith('/') || rawName.endsWith('/')) {
      return { valid: false, error: '分支名称不能以 "/" 开头或结尾。' };
    }
    if (rawName.endsWith('.')) {
      return { valid: false, error: '分支名称不能以 "." 结尾。' };
    }
    if (rawName.includes('..') || rawName.includes('//') || rawName.includes('@{')) {
      return { valid: false, error: '分支名称包含非法的 Git 引用序列（.. / // / @{）。' };
    }
    if (/[~^?*[\\]/.test(rawName)) {
      return { valid: false, error: '分支名称包含 Git 禁止字符（~ ^ ? * [ \\）。' };
    }
    for (const seg of rawName.split('/')) {
      if (seg.length === 0 || seg === '.' || seg === '..' || seg.startsWith('.')) {
        return { valid: false, error: `分支路径段 "${seg}" 非法：不能空段或以 "." 开头。` };
      }
      if (seg.endsWith('.lock')) {
        return { valid: false, error: '分支名称或路径段不能以 ".lock" 结尾。' };
      }
    }
    if (existingLocalBranches !== undefined && existingLocalBranches.includes(rawName)) {
      return { valid: false, error: `本地已存在同名分支 "${rawName}"。` };
    }
    return { valid: true, error: null };
  }
