// IPC 结构化错误契约与拒绝值归一化工具

/** 后端细分结构化错误码 */
export type CommandErrorCode =
  | 'NotImplemented'
  | 'ExternalLock'
  | 'StaleState'
  | 'RepoConflict'
  | 'AuthFailed'
  | 'HookFailed'
  | 'GitCliFailed'
  | 'Cancelled'
  | 'InvalidInput'
  | 'IoError'
  | 'SerializationError'
  | 'Internal';

const COMMAND_ERROR_CODES: ReadonlySet<CommandErrorCode> = new Set<CommandErrorCode>([
  'NotImplemented',
  'ExternalLock',
  'StaleState',
  'RepoConflict',
  'AuthFailed',
  'HookFailed',
  'GitCliFailed',
  'Cancelled',
  'InvalidInput',
  'IoError',
  'SerializationError',
  'Internal',
]);

/** 前后端统一的 IPC 结构化错误 */
export interface CommandError {
  code: CommandErrorCode;
  message: string;
  retryable: boolean;
  details: unknown | null;
  operationId?: string;
  latestStateVersion?: number;
  latestIndexVersion?: number;
}

/** 判定未知异常是否为冻结的 CommandError 结构 */
export function isCommandError(err: unknown): err is CommandError {
  if (err === null || typeof err !== 'object') {
    return false;
  }

  const candidate = err as Record<string, unknown>;
  if (
    typeof candidate.code !== 'string' ||
    !COMMAND_ERROR_CODES.has(candidate.code as CommandErrorCode)
  ) {
    return false;
  }

  if (typeof candidate.message !== 'string') {
    return false;
  }

  if (typeof candidate.retryable !== 'boolean') {
    return false;
  }

  if (!('details' in candidate)) {
    return false;
  }

  if (
    candidate.operationId !== undefined &&
    typeof candidate.operationId !== 'string'
  ) {
    return false;
  }

  if (
    candidate.latestStateVersion !== undefined &&
    typeof candidate.latestStateVersion !== 'number'
  ) {
    return false;
  }

  if (
    candidate.latestIndexVersion !== undefined &&
    typeof candidate.latestIndexVersion !== 'number'
  ) {
    return false;
  }

  return true;
}

/** 将任意拒绝值（对象、JSON 字符串、Error、未知值）归一化为 CommandError */
export function normalizeCommandError(err: unknown): CommandError {
  if (isCommandError(err)) {
    return err;
  }

  if (typeof err === 'string') {
    try {
      const parsed: unknown = JSON.parse(err);
      if (isCommandError(parsed)) {
        return parsed;
      }
    } catch {
      // 非 JSON 字符串按普通消息兜底
    }

    return {
      code: 'Internal',
      message: err.length > 0 ? err : 'Unknown IPC error',
      retryable: false,
      details: null,
    };
  }

  if (err instanceof Error) {
    try {
      const parsed: unknown = JSON.parse(err.message);
      if (isCommandError(parsed)) {
        return parsed;
      }
    } catch {
      // 非 JSON Error.message 按常规异常处理
    }

    return {
      code: 'Internal',
      message: err.message.length > 0 ? err.message : err.name,
      retryable: false,
      details: { name: err.name },
    };
  }

  return {
    code: 'Internal',
    message: err === undefined || err === null ? 'Unknown IPC error' : String(err),
    retryable: false,
    details: err ?? null,
  };
}
