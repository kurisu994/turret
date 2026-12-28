// Clone 对话框纯逻辑辅助：仓库名推导、路径自动拼接、凭据脱敏、表单前置校验与焦点恢复（供 CloneDialog.svelte 与单元测试共用）
import type {
  CommandError,
  DirectoryPickerOptions,
  DirectoryPickerOutcome,
  IpcChannelLike,
} from '$lib/ipc';
import {
  isSyncAuthMode,
  validateCloneRequest,
  type BookmarkFolder,
  type CloneCancelRequest,
  type CloneCancelResponse,
  type CloneCleanupStatus,
  type CloneRepoRequest,
  type CloneRepoResponse,
  type CloneStreamFrame,
  type SyncAuthMode,
} from '$lib/ipc_m11';

/**
 * 统一隐藏 URL 完整 userinfo（含 user:pass@、FAKE_TOKEN:x@、token@）、
 * 清理敏感查询参数（如 access_token / token / password / api_key / auth / secret 等）
 * 并脱敏 Bearer / Basic 认证令牌（与 CloneProgress.svelte 保持严格同源一致）。
 */
export function redactCloneText(input: string): string {
  return input
    .replace(/([a-zA-Z][a-zA-Z0-9+.-]*:\/\/)[^/\s@]+@/g, '$1***@')
    .replace(
      /([?&](?:access_token|private_token|oauth_token|refresh_token|id_token|x-access-token|api_key|apikey|auth|authorization|token|password|passwd|pwd|secret|signature|sig|key|jwt|session|credential)=)[^&#\s]+/gi,
      '$1***',
    )
    .replace(/\b((?:Bearer|Basic)\s+)[A-Za-z0-9._~+/=-]{6,}/gi, '$1***');
}

/** Clone 完成后回传给上层的仓库打开结果 */
export interface CloneDialogResult {
  repoId: string;
  worktreePath: string;
  folderId: string | null;
}

/** 原生窗口关闭前等待在途 Clone 取消与终态结算的结构化结果 */
export interface CloneDialogCloseWaitResult {
  status: CloneDialogStatus;
  cleanupStatus: CloneCleanupStatus | null;
  retainedTempPath: string | null;
}

/** 供主壳原生窗口关闭控制器协调在途 Clone 的句柄 */
export interface CloneDialogCloseCoordinator {
  isActive: () => boolean;
  cancelAndWaitForTerminal: () => Promise<CloneDialogCloseWaitResult>;
}

/** 与真实 OperationIpcChannel 及测试注入通道兼容的流式通道契约 */
export type CloneDialogChannelLike = IpcChannelLike<CloneStreamFrame> & {
  dispose?: () => void;
  close?: () => void;
};

/** CloneDialog.svelte 对外 Props 契约（供 App.svelte 与测试对齐） */
export interface CloneDialogProps {
  open: boolean;
  folderId: string | null;
  suggestedTargetPath: string | null;
  /** 可选书签文件夹列表，用于在 Clone 对话框内明确展示并独立选择归属分组 */
  folders?: readonly BookmarkFolder[];
  /** 是否处于 D0 隔离验收环境；为 true 时置灰「前台交互认证」并自动使用非交互认证 */
  isolatedMode?: boolean;
  /** 是否仍在等待冷启动 app_bootstrap 返回隔离态；为 true 时暂缓认证模式选择与克隆提交 */
  isolationStatePending?: boolean;
  /** 冷启动引导失败导致无法确认隔离态；为 true 时保持前台认证与提交保护并展示中文错误与重试入口（P2-01） */
  isolationStateFailed?: boolean;
  /** 冷启动引导失败的脱敏原因说明（P2-01） */
  isolationErrorMessage?: string | null;
  /** 重试冷启动环境初始化检测的回调（P2-01） */
  onRetryIsolationCheck?: () => void | Promise<unknown>;
  onClose: () => void;
  onCloned: (result: CloneDialogResult) => void;
  /** 可选回调：向主壳注册原生窗口关闭协调器，确保关闭窗口前必先取消并等待在途 Clone 终态 */
  onCloseCoordinatorReady?: (coordinator: CloneDialogCloseCoordinator | null) => void;
  cloneRepo?: (
    request: CloneRepoRequest,
    onEvent: IpcChannelLike<CloneStreamFrame>,
  ) => Promise<CloneRepoResponse>;
  cancelClone?: (request: CloneCancelRequest) => Promise<CloneCancelResponse>;
  createChannel?: (
    operationId: string,
    onFrame: (frame: CloneStreamFrame) => void,
  ) => CloneDialogChannelLike | Promise<CloneDialogChannelLike>;
  generateOperationId?: () => string;
  checkTargetPath?: (targetPath: string) => string | null;
  /** 可选注入系统原生文件夹选择器（供独立组件测试覆盖） */
  pickDirectory?: (options?: DirectoryPickerOptions) => Promise<DirectoryPickerOutcome>;
}

/** Clone 对话框运行期状态机枚举 */
export type CloneDialogStatus =
  | 'idle'
  | 'running'
  | 'cancelling'
  | 'completed'
  | 'failed'
  | 'cancelled';

/** 可在关闭对话框后恢复焦点的元素抽象 */
export interface CloneDialogFocusableTarget {
  focus(): void;
}

/** 检查字符串是否包含 NUL、换行符或其他 ASCII 控制字符（0x00..=0x1F 与 0x7F） */
function containsControlChar(value: string): boolean {
  for (let i = 0; i < value.length; i += 1) {
    const code = value.charCodeAt(i);
    if (code <= 0x1f || code === 0x7f) {
      return true;
    }
  }
  return false;
}

/** 脱敏 CommandError 中的敏感信息 */
export function sanitizeCloneError(error: CommandError): CommandError {
  const redactedMessage = redactCloneText(error.message);
  if (redactedMessage === error.message) {
    return error;
  }
  return {
    ...error,
    message: redactedMessage,
  };
}

/**
 * 判定后端错误是否为「目标路径已存在」保护拦截（准确匹配后端真实错误模板，绝不依据路径名中的 "empty" 误判）
 */
export function isExistingTargetPathError(error: CommandError): boolean {
  const lower = error.message.toLowerCase();
  return (
    lower.includes('already exists; refusing to overwrite') ||
    lower.includes('already exists and is not a directory') ||
    lower.includes('already exists and is not empty') ||
    lower.includes('already exists and is non-empty') ||
    lower.includes('target path already exists') ||
    lower.includes('is already a git repository') ||
    (lower.includes('destination path') &&
      lower.includes('already exists')) ||
    error.message.includes('非空') ||
    (error.message.includes('已存在') &&
      (error.message.includes('目录') || error.message.includes('路径')))
  );
}

/** 向后兼容导出别名 */
export const isExistingNonEmptyDirError = isExistingTargetPathError;

/** 将克隆结构化错误格式化为易读且已脱敏的中文提示 */
export function formatCloneError(error: CommandError): string {
  const safe = sanitizeCloneError(error);
  if (isExistingTargetPathError(safe)) {
    if (safe.message.includes('非空') || safe.message.includes('已存在')) {
      return `[${safe.code}] ${safe.message}`;
    }
    const lower = safe.message.toLowerCase();
    if (lower.includes('not empty') || lower.includes('non-empty')) {
      return `[${safe.code}] 目标目录已存在且非空，无法覆盖（${safe.message}）。请选择尚不存在的目标目录后重试。`;
    }
    return `[${safe.code}] 目标路径已存在，Clone 拒绝覆盖既有目录或文件（${safe.message}）。请选择尚不存在的目标目录后重试。`;
  }
  return `[${safe.code}] ${safe.message}`;
}

/**
 * 从远程地址（支持 https://、ssh://、git@...、file:// 与本地路径）安全推导默认仓库目录名。
 * 遇到空串、控制字符、前导 `-` 或非法目录名（`.` / `..`）返回 null。
 */
export function deriveRepoNameFromRemoteUrl(rawUrl: string): string | null {
  const trimmed = rawUrl.trim();
  if (
    trimmed.length === 0 ||
    trimmed.startsWith('-') ||
    containsControlChar(trimmed)
  ) {
    return null;
  }

  // 去除查询参数与片段标识
  const withoutQuery = trimmed.split(/[?#]/, 1)[0] ?? '';
  const withoutTrailingSlash = withoutQuery.replace(/[\\/]+$/, '');
  if (withoutTrailingSlash.length === 0) {
    return null;
  }

  let pathPart = withoutTrailingSlash;
  if (!pathPart.includes('://')) {
    // 处理 SCP 风格地址（如 git@github.com:org/repo.git），排除 Windows 盘符路径（如 C:\repos\demo）
    const isWindowsDrive = /^[A-Za-z]:[\\/]/.test(pathPart);
    if (!isWindowsDrive) {
      const colonIdx = pathPart.lastIndexOf(':');
      if (colonIdx >= 0 && colonIdx < pathPart.length - 1) {
        pathPart = pathPart.slice(colonIdx + 1);
      }
    }
  } else {
    // 剥离 scheme://authority 仅保留路径段，避免将纯域名误判为仓库名
    const schemeEnd = pathPart.indexOf('://') + 3;
    const firstPathSep = pathPart.indexOf('/', schemeEnd);
    if (firstPathSep < 0) {
      return null;
    }
    pathPart = pathPart.slice(firstPathSep + 1);
  }

  const segments = pathPart.split(/[\\/]+/).filter((part) => part.length > 0);
  if (segments.length === 0) {
    return null;
  }

  const lastSegment = segments[segments.length - 1];
  const repoName = lastSegment.replace(/\.git$/i, '').trim();
  if (
    repoName.length === 0 ||
    repoName === '.' ||
    repoName === '..' ||
    repoName.startsWith('-') ||
    containsControlChar(repoName) ||
    repoName.includes(':')
  ) {
    return null;
  }

  return repoName;
}

/**
 * 当存在基准目标目录且用户尚未手动改写目标路径时，根据远程地址自动拼接仓库目录名。
 * 若基准目录为空返回空串；若基准目录末段已与仓库名一致则不重复拼接。
 */
export function buildAutoTargetPath(
  basePath: string | null,
  remoteUrl: string,
): string {
  if (basePath === null) {
    return '';
  }
  const trimmedBase = basePath.trim();
  if (trimmedBase.length === 0) {
    return '';
  }

  const repoName = deriveRepoNameFromRemoteUrl(remoteUrl);
  if (repoName === null) {
    return trimmedBase;
  }

  const useBackslash =
    (/^[A-Za-z]:[\\/]/.test(trimmedBase) || trimmedBase.startsWith('\\\\')) &&
    trimmedBase.includes('\\');
  const sep = useBackslash ? '\\' : '/';
  const strippedBase =
    trimmedBase === '/' || /^[A-Za-z]:[\\/]$/.test(trimmedBase)
      ? trimmedBase
      : trimmedBase.replace(/[\\/]+$/, '');

  const existingParts = strippedBase
    .split(/[\\/]+/)
    .filter((part) => part.length > 0);
  if (
    existingParts.length > 0 &&
    existingParts[existingParts.length - 1] === repoName
  ) {
    return strippedBase;
  }

  if (strippedBase.endsWith('/') || strippedBase.endsWith('\\')) {
    return `${strippedBase}${repoName}`;
  }
  return `${strippedBase}${sep}${repoName}`;
}

/** 提交前表单校验：覆盖空值、控制字符、前导 `-` 注入、分支格式、冻结 validateCloneRequest 与可选目录预检 */
export function validateCloneFormInput(input: {
  remoteUrl: string;
  targetPath: string;
  branch: string;
  authMode: SyncAuthMode;
  operationId: string;
  checkTargetPath?: (targetPath: string) => string | null;
}): string | null {
  const trimmedRemote = input.remoteUrl.trim();
  if (trimmedRemote.length === 0) {
    return '请输入远程仓库地址（支持 HTTPS、SSH 或本地路径）。';
  }
  if (containsControlChar(input.remoteUrl)) {
    return '远程仓库地址不得包含换行符或控制字符。';
  }
  if (trimmedRemote.startsWith('-')) {
    return '远程仓库地址不得以 "-" 开头（防止 Git 参数注入）。';
  }

  // 仅在判空时使用 trim()，实际预检、请求校验与提交全程保留原始目标路径（防止静默裁剪尾随空格绕过后端路径保护）
  if (input.targetPath.trim().length === 0) {
    return '请输入克隆目标目录路径。';
  }
  if (containsControlChar(input.targetPath)) {
    return '目标目录路径不得包含换行符或控制字符。';
  }

  const trimmedBranch = input.branch.trim();
  const normalizedBranch = trimmedBranch.length > 0 ? trimmedBranch : null;
  if (normalizedBranch !== null) {
    if (containsControlChar(input.branch) || /\s/.test(trimmedBranch)) {
      return '分支名称不得包含空白或控制字符。';
    }
    if (trimmedBranch.startsWith('-')) {
      return '分支名称不得以 "-" 开头（防止 Git 参数注入）。';
    }
  }

  if (!isSyncAuthMode(input.authMode)) {
    return '请选择有效的远程认证模式。';
  }

  const validation = validateCloneRequest({
    remoteUrl: trimmedRemote,
    targetPath: input.targetPath,
    branch: normalizedBranch,
    authMode: input.authMode,
    operationId: input.operationId,
  });
  if (!validation.ok) {
    return validation.errors.join('；');
  }

  if (input.checkTargetPath !== undefined) {
    const pathCheckError = input.checkTargetPath(input.targetPath);
    if (typeof pathCheckError === 'string' && pathCheckError.trim().length > 0) {
      return pathCheckError.trim();
    }
  }

  return null;
}

/** 安全捕获可在弹窗关闭时归还焦点的当前聚焦元素 */
export function captureRestoreFocusTarget(
  element: unknown,
): CloneDialogFocusableTarget | null {
  if (element === null || element === undefined || typeof element !== 'object') {
    return null;
  }
  const focusFn: unknown = Reflect.get(element, 'focus');
  if (typeof focusFn !== 'function') {
    return null;
  }
  return {
    focus() {
      Reflect.apply(focusFn, element, []);
    },
  };
}

let fallbackOperationSeq = 0;

/** 默认 operationId 生成器：优先使用 crypto.randomUUID() */
export function defaultGenerateOperationId(): string {
  if (
    typeof globalThis.crypto !== 'undefined' &&
    typeof globalThis.crypto.randomUUID === 'function'
  ) {
    return globalThis.crypto.randomUUID();
  }
  fallbackOperationSeq += 1;
  return `clone-op-${Date.now()}-${fallbackOperationSeq}`;
}
