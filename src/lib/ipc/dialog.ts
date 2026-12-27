// 原生系统文件夹选择对话框协议封装（复用冻结 action_dispatch，支持三态降级与既有测试宿主无缝兼容）

/** 通过冻结 action_dispatch 唤起系统原生目录选择器的动作前缀 */
export const PICK_DIRECTORY_ACTION_PREFIX = 'dialog.pick_directory';

/** 系统原生目录选择对话框可选参数 */
export interface DirectoryPickerOptions {
  /** 对话框标题或说明文本 */
  title?: string | null;
  /** 确认按钮文案（例如「打开」「选择」） */
  prompt?: string | null;
  /** 可选初始定位目录（不存在或非法时由后端安全忽略） */
  defaultPath?: string | null;
  /** 是否允许用户在系统弹窗内新建文件夹 */
  canCreateDirectories?: boolean;
}

/** 系统原生目录选择器的三态结果：选中、用户取消或当前运行环境不支持 */
export type DirectoryPickerOutcome =
  | { status: 'selected'; path: string }
  | { status: 'cancelled' }
  | { status: 'unsupported' };

function sanitizeOptionalText(value: string | null | undefined): string | undefined {
  if (typeof value !== 'string') {
    return undefined;
  }
  const trimmed = value.trim();
  if (trimmed.length === 0) {
    return undefined;
  }
  for (let i = 0; i < trimmed.length; i += 1) {
    const code = trimmed.charCodeAt(i);
    if (code <= 0x1f || code === 0x7f) {
      return undefined;
    }
  }
  return trimmed;
}

/** 构造调用后端 `dialog.pick_directory` 的 `actionId` 字符串 */
export function buildPickDirectoryActionId(
  options?: DirectoryPickerOptions,
): string {
  if (!options) {
    return PICK_DIRECTORY_ACTION_PREFIX;
  }
  const payload: Record<string, string | boolean> = {};
  const title = sanitizeOptionalText(options.title);
  if (title !== undefined) {
    payload.title = title;
  }
  const prompt = sanitizeOptionalText(options.prompt);
  if (prompt !== undefined) {
    payload.prompt = prompt;
  }
  if (typeof options.defaultPath === 'string' && options.defaultPath.trim().length > 0) {
    let hasControl = false;
    for (let i = 0; i < options.defaultPath.length; i += 1) {
      const code = options.defaultPath.charCodeAt(i);
      if (code <= 0x1f || code === 0x7f) {
        hasControl = true;
        break;
      }
    }
    if (!hasControl) {
      payload.defaultPath = options.defaultPath;
    }
  }
  if (options.canCreateDirectories === true) {
    payload.canCreateDirectories = true;
  }

  if (Object.keys(payload).length === 0) {
    return PICK_DIRECTORY_ACTION_PREFIX;
  }
  return `${PICK_DIRECTORY_ACTION_PREFIX}:${JSON.stringify(payload)}`;
}

/**
 * 解析后端 `dialog.pick_directory` 返回值：
 * - `null` / `undefined` 或未明确标记 `supported: true` 的返回一律视为 `unsupported`（兼容内存测试桩安全回退）；
 * - `supported: true` 且 `cancelled: true` 视为用户主动取消；
 * - `supported: true` 且 `path` 非空字符串时保留原始路径字节语义返回 `selected`。
 */
export function parsePickDirectoryResponse(raw: unknown): DirectoryPickerOutcome {
  if (raw === null || raw === undefined || typeof raw !== 'object' || Array.isArray(raw)) {
    return { status: 'unsupported' };
  }
  const supported: unknown = Reflect.get(raw, 'supported');
  if (supported !== true) {
    return { status: 'unsupported' };
  }
  const cancelled: unknown = Reflect.get(raw, 'cancelled');
  if (cancelled === true) {
    return { status: 'cancelled' };
  }
  const rawPath: unknown = Reflect.get(raw, 'path');
  if (typeof rawPath === 'string' && rawPath.trim().length > 0) {
    return { status: 'selected', path: rawPath };
  }
  return { status: 'cancelled' };
}
