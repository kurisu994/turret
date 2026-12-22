<script module lang="ts">
  // 活动输出面板纯控制器、敏感凭据兜底脱敏与流监听终态解绑模块（供组件与单元测试共用）
  import {
    IPC_COMMANDS,
    invokeCommand,
    listenIpcEvent,
    normalizeCommandError,
    type CommandError,
    type CommandErrorCode,
    type IpcChannelLike,
    type IpcEventEnvelope,
    type IpcStreamFrame,
    type UnlistenFn,
  } from '$lib/ipc';
  import {
    REPO_COMMIT_HOOK_OUTPUT_EVENT,
    type CommitHookOutputEvent,
  } from '$stores/draft.svelte';

  /** 单个活动任务默认最大保留输出行数（超出裁剪头部防内存膨胀） */
  export const DEFAULT_MAX_LINES_PER_TASK = 1000;

  /** 活动历史默认最大保留任务数量 */
  export const DEFAULT_MAX_TASKS = 50;

  /** 活动任务生命周期状态 */
  export type ActivityTaskStatus = 'running' | 'completed' | 'failed' | 'cancelled';

  /** 后端通过 action_dispatch 取消在途操作的动作前缀（与 Rust lib.rs 契约对齐） */
  export const BACKEND_OPERATION_CANCEL_PREFIX = 'operation.cancel:';

  /** 后端 Hook 输出事件兼容载荷（支持可选显式 stream 字段以优先采信真实流类型） */
  export type ActivityHookOutputPayload = CommitHookOutputEvent & {
    stream?: ActivityOutputStream;
  };

  /** 活动流终态集合（进入终态后立即自动解绑全部监听并拒绝迟到输出） */
  export const TERMINAL_ACTIVITY_STATUSES: ReadonlySet<ActivityTaskStatus> = new Set([
    'completed',
    'failed',
    'cancelled',
  ]);

  /** 活动输出流通道类型（stdout / stderr / system 分色渲染） */
  export type ActivityOutputStream = 'stdout' | 'stderr' | 'system';

  /** 单条已脱敏的活动输出行 */
  export interface ActivityOutputLine {
    id: string;
    seq: number;
    stream: ActivityOutputStream;
    text: string;
    timestampMs: number;
  }

  /** 单个活动任务的完整只读快照 */
  export interface ActivityTaskRecord {
    taskId: string;
    operationId: string;
    requestId: string | null;
    repoId: string | null;
    title: string;
    operationType: string;
    status: ActivityTaskStatus;
    cancellable: boolean;
    cancelling: boolean;
    phase: string | null;
    percent: number | null;
    startedAtMs: number;
    finishedAtMs: number | null;
    durationMs: number;
    lines: readonly ActivityOutputLine[];
    truncatedLineCount: number;
    errorSummary: string | null;
    errorCode: CommandErrorCode | null;
    exitCode: number | null;
    /** 标识该任务是否仍持有活跃流订阅句柄；终态时强制为 false */
    subscriptionActive: boolean;
  }

  /** 面向工具栏与状态区展示的活动聚合摘要 */
  export interface ActivityTaskSummary {
    runningCount: number;
    failedCount: number;
    completedCount: number;
    cancelledCount: number;
    totalCount: number;
    activeTitle: string | null;
    hasRunning: boolean;
    hasFailure: boolean;
  }

  /** 启动新活动任务的入参 */
  export interface StartActivityTaskInput {
    taskId?: string;
    operationId?: string;
    requestId?: string | null;
    repoId?: string | null;
    title: string;
    operationType: string;
    /** 是否允许取消（默认严格为 false；即使传 true 也必须同时绑定真实取消回调或后端取消路径） */
    cancellable?: boolean;
    /** 显式声明后端已为该 operationId 注册可取消令牌（经 action_dispatch operation.cancel:<id> 取消） */
    backendCancellable?: boolean;
    phase?: string | null;
    startedAtMs?: number;
    /** 绑定该任务专属的取消回调 */
    onCancel?: ActivityCancelHandler;
    /** 自动选中展示该任务（默认 true） */
    select?: boolean;
  }

  /** 追加单条活动输出行的入参 */
  export interface AppendActivityOutputInput {
    stream: ActivityOutputStream;
    text: string;
    seq?: number;
    timestampMs?: number;
  }

  /** 任务取消处理器签名 */
  export type ActivityCancelHandler = (
    task: ActivityTaskRecord,
  ) => void | Promise<void>;

  /** 活动控制器状态快照 */
  export interface ActivityControllerState {
    tasks: readonly ActivityTaskRecord[];
    selectedTaskId: string | null;
    summary: ActivityTaskSummary;
    activeSubscriptionCount: number;
    disposed: boolean;
  }

  /** 活动控制器创建配置 */
  export interface ActivityControllerOptions {
    maxLinesPerTask?: number;
    maxTasks?: number;
    /** 可注入时钟函数，便于单元测试确定性验证耗时计算 */
    now?: () => number;
    /** 控制器级默认取消处理器 */
    onCancelTask?: ActivityCancelHandler;
  }

  /** 活动流与取消面板纯控制器接口 */
  export interface ActivityController {
    getState(): ActivityControllerState;
    getTask(taskId: string): ActivityTaskRecord | null;
    getTaskByOperationId(operationId: string): ActivityTaskRecord | null;
    getSelectedTask(): ActivityTaskRecord | null;
    getSummary(): ActivityTaskSummary;
    getActiveSubscriptionCount(taskId?: string): number;
    canCancel(taskId: string, hasOverrideHandler?: boolean): boolean;
    subscribe(listener: (state: ActivityControllerState) => void): () => void;
    startTask(input: StartActivityTaskInput): ActivityTaskRecord;
    selectTask(taskId: string | null): boolean;
    appendOutput(taskId: string, input: AppendActivityOutputInput): boolean;
    updateProgress(
      taskId: string,
      progress: {
        phase?: string | null;
        percent?: number | null;
        message?: string | null;
        seq?: number;
      },
    ): boolean;
    ingestStreamFrame(taskId: string, frame: IpcStreamFrame): boolean;
    ingestHookOutputEvent(
      envelope: IpcEventEnvelope<ActivityHookOutputPayload>,
    ): boolean;
    bindTaskCleanup(taskId: string, cleanup: () => void): () => void;
    bindSelectionCleanup(cleanup: () => void): () => void;
    attachIpcChannel(taskId: string, channel: IpcChannelLike<IpcStreamFrame>): () => void;
    subscribeTaskIpcEvent<T = unknown>(
      taskId: string,
      eventName: string,
      handler: (envelope: IpcEventEnvelope<T>) => void,
    ): Promise<() => void>;
    completeTask(
      taskId: string,
      options?: { message?: string | null; exitCode?: number | null; finishedAtMs?: number },
    ): boolean;
    failTask(
      taskId: string,
      error: CommandError | string | unknown,
      options?: { exitCode?: number | null; finishedAtMs?: number },
    ): boolean;
    markCancelled(
      taskId: string,
      options?: {
        message?: string | null;
        finishedAtMs?: number;
        stateVersion?: number | null;
      },
    ): boolean;
    requestCancel(
      taskId: string,
      overrideHandler?: ActivityCancelHandler,
    ): Promise<boolean>;
    clearFinishedTasks(): number;
    dispose(): void;
  }

  /** 通过冻结 IPC action_dispatch 向后端发送基于 operationId 的真实操作取消指令 */
  export function invokeCancelBackendOperation(
    operationId: string,
    repoId: string | null = null,
  ): Promise<void> {
    const trimmed = operationId.trim();
    if (trimmed.length === 0) {
      return Promise.reject(
        normalizeCommandError({
          code: 'InvalidInput',
          message: 'Operation cancellation requires a non-empty operationId.',
          retryable: false,
          details: null,
        }),
      );
    }
    return invokeCommand(IPC_COMMANDS.ACTION_DISPATCH, {
      actionId: `${BACKEND_OPERATION_CANCEL_PREFIX}${trimmed}`,
      repoId,
    });
  }

  /** 判断任务状态是否为终态 */
  export function isTerminalActivityStatus(status: ActivityTaskStatus): boolean {
    return TERMINAL_ACTIVITY_STATUSES.has(status);
  }

  /** 将活动任务状态映射为中文可读标签 */
  export function getActivityStatusLabel(status: ActivityTaskStatus): string {
    switch (status) {
      case 'running':
        return '运行中';
      case 'completed':
        return '已完成';
      case 'failed':
        return '失败';
      case 'cancelled':
        return '已取消';
    }
  }

  /** 将毫秒耗时格式化为简洁可读字符串 */
  export function formatActivityDuration(durationMs: number): string {
    if (!Number.isFinite(durationMs) || durationMs <= 0) {
      return '0ms';
    }
    const rounded = Math.round(durationMs);
    if (rounded < 1000) {
      return `${rounded}ms`;
    }
    const seconds = rounded / 1000;
    if (seconds < 60) {
      return `${seconds.toFixed(1)}s`;
    }
    const minutes = Math.floor(seconds / 60);
    const remSeconds = Math.round(seconds % 60);
    return `${minutes}m ${remSeconds}s`;
  }

  const URL_USERINFO_TERMINATORS = new Set([
    '/',
    '?',
    '#',
    '"',
    "'",
    '<',
    '>',
    ' ',
    '\t',
    '\r',
    '\n',
  ]);

  function isWordBoundaryBefore(text: string, index: number): boolean {
    if (index <= 0) {
      return true;
    }
    const prev = text[index - 1];
    return !/[A-Za-z0-9_-]/.test(prev);
  }

  function isKeyBoundaryAfter(text: string, endIndex: number): boolean {
    if (endIndex >= text.length) {
      return true;
    }
    const next = text[endIndex];
    return !/[A-Za-z0-9_-]/.test(next);
  }

  /** 脱敏 URL 内嵌凭据（含密码中包含 `@` 字符的 authority 段） */
  function redactUrlCredentials(input: string): string {
    let out = '';
    let cursor = 0;

    while (cursor < input.length) {
      const schemeIdx = input.indexOf('://', cursor);
      if (schemeIdx === -1) {
        out += input.slice(cursor);
        break;
      }

      const schemeEnd = schemeIdx + 3;
      out += input.slice(cursor, schemeEnd);

      // 扫描到当前 URL authority 结束处，取 authority 内最后一个 `@` 以完整覆盖密码中的 `@`
      let authorityEnd = schemeEnd;
      while (
        authorityEnd < input.length &&
        !URL_USERINFO_TERMINATORS.has(input[authorityEnd])
      ) {
        authorityEnd += 1;
      }

      const authority = input.slice(schemeEnd, authorityEnd);
      const lastAtRel = authority.lastIndexOf('@');
      if (lastAtRel >= 0) {
        const userinfo = authority.slice(0, lastAtRel);
        if (userinfo.includes(':')) {
          out += '***:***@';
        } else if (userinfo.length > 0) {
          out += '***@';
        } else {
          out += '@';
        }
        cursor = schemeEnd + lastAtRel + 1;
      } else {
        cursor = schemeEnd;
      }
    }

    return out;
  }

  const SENSITIVE_KEY_EXACT: ReadonlySet<string> = new Set([
    'proxy-authorization',
    'proxy_authorization',
    'x-authorization',
    'x_authorization',
    'authorization',
    'x-api-key',
    'x_api_key',
    'x-key',
    'x_key',
    'x-auth-token',
    'x_auth_token',
    'x-access-token',
    'x_access_token',
    'raw-key',
    'raw_key',
    'rawkey',
    'access_token',
    'accesstoken',
    'refresh_token',
    'refreshtoken',
    'id_token',
    'idtoken',
    'auth_token',
    'authtoken',
    'session_token',
    'sessiontoken',
    'client_secret',
    'clientsecret',
    'private_key',
    'privatekey',
    'secret_key',
    'secretkey',
    'access_key',
    'accesskey',
    'signing_key',
    'signingkey',
    'api-key',
    'api_key',
    'apikey',
    'password',
    'passwd',
    'pwd',
    'secret',
    'token',
    'credential',
    'credentials',
  ]);

  const SENSITIVE_LAST_SEGMENTS: ReadonlySet<string> = new Set([
    'token',
    'secret',
    'password',
    'passwd',
    'apikey',
    'authtoken',
    'accesstoken',
    'refreshtoken',
    'idtoken',
    'sessiontoken',
    'authorization',
    'credential',
    'credentials',
    'privatekey',
    'secretkey',
    'accesskey',
    'signingkey',
    'clientsecret',
  ]);

  const SENSITIVE_KEY_PREFIX_SEGMENTS: ReadonlySet<string> = new Set([
    'api',
    'access',
    'secret',
    'private',
    'auth',
    'signing',
    'client',
    'master',
    'encryption',
    'bearer',
    'session',
    'ssh',
    'gpg',
    'app',
    'service',
    'token',
  ]);

  /**
   * 按词段判断完整键名（环境变量名、HTTP Header 名或 JSON 属性名）是否为敏感凭据键：
   * - 完整覆盖 `OPENAI_API_KEY`、`GITHUB_TOKEN`、`AWS_SECRET_ACCESS_KEY`、`X-Auth-Token`、`Api-Key`、`Proxy-Authorization` 等；
   * - 避免误伤 `tokenizer`、`token_count`、`max_tokens`、`password_policy`、`primary_key` 等普通诊断字段。
   */
  export function isSensitiveKeyName(rawKey: string): boolean {
    const trimmed = rawKey.trim();
    if (trimmed.length === 0) {
      return false;
    }
    const lower = trimmed.toLowerCase();
    if (SENSITIVE_KEY_EXACT.has(lower)) {
      return true;
    }

    const segments = trimmed
      .replace(/([a-z0-9])([A-Z])/g, '$1_$2')
      .replace(/([A-Z]+)([A-Z][a-z])/g, '$1_$2')
      .toLowerCase()
      .split(/[_-]+/)
      .filter((part) => part.length > 0);

    if (segments.length === 0) {
      return false;
    }

    const last = segments[segments.length - 1];
    if (SENSITIVE_LAST_SEGMENTS.has(last)) {
      return true;
    }

    if (last === 'key' && segments.length >= 2) {
      const prev = segments[segments.length - 2];
      if (SENSITIVE_KEY_PREFIX_SEGMENTS.has(prev)) {
        return true;
      }
    }

    // 自定义 X-* 认证头，如 X-Auth / X-Custom-Auth
    if (segments[0] === 'x' && last === 'auth') {
      return true;
    }

    return false;
  }

  function isAuthorizationStyleKey(normalizedKey: string): boolean {
    const lower = normalizedKey.toLowerCase();
    return (
      lower === 'authorization' ||
      lower.endsWith('-authorization') ||
      lower.endsWith('_authorization') ||
      lower.endsWith('authorization')
    );
  }

  function isKeyIdentifierChar(ch: string): boolean {
    return /[A-Za-z0-9_-]/.test(ch);
  }

  function matchSensitiveKeyAt(
    input: string,
    idx: number,
  ): { key: string; afterKey: number } | null {
    // 1. 转义双引号键，例如 \"OPENAI_API_KEY\" 或 \"x-auth-token\"
    if (input.startsWith('\\"', idx)) {
      const keyStart = idx + 2;
      let keyEnd = keyStart;
      while (keyEnd < input.length && isKeyIdentifierChar(input[keyEnd])) {
        keyEnd += 1;
      }
      if (keyEnd > keyStart && input.startsWith('\\"', keyEnd)) {
        const candidate = input.slice(keyStart, keyEnd);
        if (isSensitiveKeyName(candidate)) {
          return { key: candidate.toLowerCase(), afterKey: keyEnd + 2 };
        }
      }
      return null;
    }

    // 2. 标准单/双引号键，例如 "OPENAI_API_KEY"、"apiKey" 或 'x-api-key'
    const ch = input[idx];
    if ((ch === '"' || ch === "'") && (idx === 0 || input[idx - 1] !== '\\')) {
      const keyStart = idx + 1;
      let keyEnd = keyStart;
      while (keyEnd < input.length && isKeyIdentifierChar(input[keyEnd])) {
        keyEnd += 1;
      }
      if (keyEnd > keyStart && keyEnd < input.length && input[keyEnd] === ch) {
        const candidate = input.slice(keyStart, keyEnd);
        if (isSensitiveKeyName(candidate)) {
          return { key: candidate.toLowerCase(), afterKey: keyEnd + 1 };
        }
      }
      return null;
    }

    // 3. 无引号完整标识符键（如 OPENAI_API_KEY=...、GITHUB_TOKEN=...、X-Auth-Token: ...），消除 \b 被下划线割裂的缺陷
    if (isWordBoundaryBefore(input, idx) && isKeyIdentifierChar(input[idx])) {
      let keyEnd = idx;
      while (keyEnd < input.length && isKeyIdentifierChar(input[keyEnd])) {
        keyEnd += 1;
      }
      if (keyEnd > idx && isKeyBoundaryAfter(input, keyEnd)) {
        const candidate = input.slice(idx, keyEnd);
        if (isSensitiveKeyName(candidate)) {
          return { key: candidate.toLowerCase(), afterKey: keyEnd };
        }
      }
    }

    return null;
  }

  function isUnquotedValueDelimiter(ch: string): boolean {
    return (
      ch === ' ' ||
      ch === '\t' ||
      ch === '\r' ||
      ch === '\n' ||
      ch === '&' ||
      ch === ';' ||
      ch === ',' ||
      ch === '}' ||
      ch === ']' ||
      ch === ')' ||
      ch === '"' ||
      ch === "'"
    );
  }

  const HTTP_AUTH_SCHEMES: ReadonlySet<string> = new Set([
    'bearer',
    'basic',
    'token',
    'negotiate',
    'ntlm',
    'oauth',
    'apikey',
  ]);

  const MULTI_PARAM_AUTH_SCHEMES: ReadonlySet<string> = new Set([
    'digest',
    'aws4-hmac-sha256',
  ]);

  /** 脱敏敏感键值对、含下划线环境变量、HTTP Header（Authorization / X-API-Key / 自定义认证头）与 JSON 凭据字段 */
  function redactKeyValueSecrets(input: string): string {
    let out = '';
    let idx = 0;

    while (idx < input.length) {
      const matched = matchSensitiveKeyAt(input, idx);
      if (matched !== null) {
        let sepIdx = matched.afterKey;
        while (sepIdx < input.length && (input[sepIdx] === ' ' || input[sepIdx] === '\t')) {
          sepIdx += 1;
        }

        if (sepIdx < input.length && (input[sepIdx] === '=' || input[sepIdx] === ':')) {
          let valStart = sepIdx + 1;
          while (
            valStart < input.length &&
            (input[valStart] === ' ' || input[valStart] === '\t')
          ) {
            valStart += 1;
          }

          if (valStart < input.length) {
            // A. 转义引号包裹值 \"...\"
            if (input.startsWith('\\"', valStart)) {
              let scan = valStart + 2;
              let closed = false;
              while (scan < input.length) {
                if (input[scan] === '\n' || input[scan] === '\r') {
                  break;
                }
                if (input.startsWith('\\"', scan)) {
                  scan += 2;
                  closed = true;
                  break;
                }
                if (input[scan] === '\\' && scan + 1 < input.length) {
                  scan += 2;
                } else {
                  scan += 1;
                }
              }
              out += input.slice(idx, valStart) + '\\"[REDACTED]' + (closed ? '\\"' : '');
              idx = scan;
              continue;
            }

            // B. 单/双引号包裹值 "..." 或 '...'
            const quote = input[valStart];
            if (quote === '"' || quote === "'") {
              let scan = valStart + 1;
              let closed = false;
              while (scan < input.length) {
                if (input[scan] === '\n' || input[scan] === '\r') {
                  break;
                }
                if (input[scan] === '\\' && scan + 1 < input.length) {
                  scan += 2;
                } else if (input[scan] === quote) {
                  scan += 1;
                  closed = true;
                  break;
                } else {
                  scan += 1;
                }
              }
              out +=
                input.slice(idx, valStart) + quote + '[REDACTED]' + (closed ? quote : '');
              idx = scan;
              continue;
            }

            // C. 无引号值（Authorization 与携带认证方案前缀的自定义头均支持 Scheme + Credential 双词及多参数脱敏）
            let valEnd = valStart;
            while (valEnd < input.length && !isUnquotedValueDelimiter(input[valEnd])) {
              valEnd += 1;
            }

            if (valEnd > valStart) {
              const firstLower = input.slice(valStart, valEnd).toLowerCase();
              const isAuthHeader = isAuthorizationStyleKey(matched.key);
              const startsWithAuthScheme =
                HTTP_AUTH_SCHEMES.has(firstLower) ||
                MULTI_PARAM_AUTH_SCHEMES.has(firstLower);

              if (isAuthHeader || startsWithAuthScheme) {
                let next = valEnd;
                while (
                  next < input.length &&
                  (input[next] === ' ' || input[next] === '\t')
                ) {
                  next += 1;
                }
                if (next > valEnd && next < input.length) {
                  if (MULTI_PARAM_AUTH_SCHEMES.has(firstLower)) {
                    // Digest / AWS4-HMAC-SHA256 等多参数认证头脱敏至当前行尾
                    let lineEnd = next;
                    while (
                      lineEnd < input.length &&
                      input[lineEnd] !== '\n' &&
                      input[lineEnd] !== '\r'
                    ) {
                      lineEnd += 1;
                    }
                    valEnd = lineEnd;
                  } else {
                    let secondEnd = next;
                    while (
                      secondEnd < input.length &&
                      !isUnquotedValueDelimiter(input[secondEnd])
                    ) {
                      secondEnd += 1;
                    }
                    const secondSlice = input.slice(next, secondEnd);
                    if (secondSlice.length > 0) {
                      if (HTTP_AUTH_SCHEMES.has(firstLower)) {
                        // 明确认证方案（Basic / Bearer / Token 等）紧随的凭据允许包含 Base64 `=`/`==` 及 `:`/`=`
                        valEnd = secondEnd;
                      } else if (
                        isAuthHeader &&
                        !secondSlice.includes('=') &&
                        !secondSlice.includes(':')
                      ) {
                        valEnd = secondEnd;
                      }
                    }
                  }
                }
              }

              out += input.slice(idx, valStart) + '[REDACTED]';
              idx = valEnd;
              continue;
            }
          }
        }
      }

      out += input[idx];
      idx += 1;
    }

    return out;
  }

  /** 脱敏独立出现的 Bearer / Basic 认证令牌 */
  function redactAuthSchemes(input: string): string {
    return input.replace(
      /(^|[^A-Za-z0-9_-])(Bearer|Basic)[ \t]+([^\s"',;]+)/gi,
      (_match, lead: string, scheme: string) => {
        const normalizedScheme =
          scheme.toLowerCase() === 'bearer' ? 'Bearer' : 'Basic';
        return `${lead}${normalizedScheme} [REDACTED]`;
      },
    );
  }

  /** 脱敏裸露的常见 API Key、Git 平台 PAT、云密钥与 JWT 令牌 */
  function redactKnownTokenPrefixes(input: string): string {
    let text = input;
    text = text.replace(
      /(^|[^A-Za-z0-9_-])(?:github_pat_[A-Za-z0-9_-]{10,}|gh[pousr]_[A-Za-z0-9_-]{10,}|gl(?:pat|dt|rt)-[A-Za-z0-9_-]{10,}|xox[baprs]-[A-Za-z0-9-]{10,}|npm_[A-Za-z0-9_-]{10,}|pypi-[A-Za-z0-9_-]{10,})/g,
      (_match, lead: string) => `${lead}[REDACTED_TOKEN]`,
    );
    text = text.replace(
      /(^|[^A-Za-z0-9_-])(?:sk-[A-Za-z0-9_-]{8,}|(?:AKIA|ASIA)[0-9A-Z]{16})(?![A-Za-z0-9_-])/g,
      (_match, lead: string) => `${lead}[REDACTED_KEY]`,
    );
    text = text.replace(
      /(^|[^A-Za-z0-9_-])eyJ[A-Za-z0-9_-]{8,}\.eyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}/g,
      (_match, lead: string) => `${lead}[REDACTED_TOKEN]`,
    );
    return text;
  }

  /**
   * 活动面板与工具栏统一的敏感凭据前端脱敏：
   * 统一屏蔽 URL user:pass@host、含下划线环境变量、Authorization / X-API-Key / 自定义认证头、
   * Bearer / Basic 令牌、敏感 KV / JSON 字段及常见 sk- / ghp_ / glpat- / github_pat_ / AWS / JWT 凭据。
   */
  export function redactActivityText(raw: string): string {
    if (raw.length === 0) {
      return '';
    }
    const step1 = redactUrlCredentials(raw);
    const step2 = redactKeyValueSecrets(step1);
    const step3 = redactAuthSchemes(step2);
    return redactKnownTokenPrefixes(step3);
  }

  /** 深度递归脱敏任意错误详情结构（覆盖嵌套对象敏感键名、数组与字符串，防循环引用） */
  export function redactUnknownValue(
    value: unknown,
    seen: WeakSet<object> = new WeakSet(),
  ): unknown {
    if (value === null || value === undefined) {
      return value;
    }
    if (typeof value === 'string') {
      return redactActivityText(value);
    }
    if (typeof value !== 'object') {
      return value;
    }
    if (seen.has(value)) {
      return '[Circular]';
    }
    seen.add(value);

    if (Array.isArray(value)) {
      return value.map((item) => redactUnknownValue(item, seen));
    }

    const out: Record<string, unknown> = {};
    for (const [key, fieldValue] of Object.entries(value)) {
      if (isSensitiveKeyName(key)) {
        if (fieldValue === null || fieldValue === undefined || fieldValue === '') {
          out[key] = fieldValue;
        } else if (typeof fieldValue === 'object') {
          out[key] = redactUnknownValue(fieldValue, seen);
        } else {
          out[key] = '[REDACTED]';
        }
      } else {
        out[key] = redactUnknownValue(fieldValue, seen);
      }
    }
    return out;
  }

  /** 对 CommandError 的 message 与嵌套 details 执行统一递归脱敏 */
  export function redactCommandError(error: CommandError): CommandError {
    const sanitizedMessage = redactActivityText(error.message);
    const sanitizedDetails =
      error.details === null || error.details === undefined
        ? error.details
        : redactUnknownValue(error.details);
    return {
      ...error,
      message: sanitizedMessage,
      details: sanitizedDetails,
    };
  }

  /** 仅当事件未提供显式 stream 字段时执行的兜底流类型推断（排除 0 failed / 0 errors 等无错汇总） */
  function inferFallbackHookStream(line: string): ActivityOutputStream {
    // 先移除 "0 failed" / "0 errors" / "no errors" / "zero failures" 等非错误计数短语
    const scrubbed = line.replace(
      /\b(?:0|no|zero)\s+(?:errors?|failures?|failed)\b/gi,
      'zero_ok',
    );
    if (
      /^\s*(?:error|fatal|panic|stderr)\s*:/i.test(scrubbed) ||
      /\b(?:error|fatal|failed|denied|rejected)\b/i.test(scrubbed)
    ) {
      return 'stderr';
    }
    return 'stdout';
  }

  /** 计算活动任务集合的聚合计数与当前活跃摘要 */
  export function computeActivitySummary(
    tasks: readonly ActivityTaskRecord[],
  ): ActivityTaskSummary {
    let runningCount = 0;
    let failedCount = 0;
    let completedCount = 0;
    let cancelledCount = 0;
    let activeTitle: string | null = null;

    for (const task of tasks) {
      switch (task.status) {
        case 'running':
          runningCount += 1;
          if (activeTitle === null) {
            activeTitle = task.title;
          }
          break;
        case 'failed':
          failedCount += 1;
          break;
        case 'completed':
          completedCount += 1;
          break;
        case 'cancelled':
          cancelledCount += 1;
          break;
      }
    }

    return {
      runningCount,
      failedCount,
      completedCount,
      cancelledCount,
      totalCount: tasks.length,
      activeTitle,
      hasRunning: runningCount > 0,
      hasFailure: failedCount > 0,
    };
  }

  function extractExitCodeFromError(error: CommandError): number | null {
    if (error.details === null || typeof error.details !== 'object') {
      return null;
    }
    const raw = Reflect.get(error.details, 'exitCode');
    return typeof raw === 'number' && Number.isFinite(raw) ? raw : null;
  }

  function extractStderrFromError(error: CommandError): string | null {
    if (error.details === null || typeof error.details !== 'object') {
      return null;
    }
    const raw = Reflect.get(error.details, 'stderr');
    return typeof raw === 'string' && raw.trim().length > 0 ? raw : null;
  }

  interface InternalTaskEntry {
    readonly instanceId: number;
    taskId: string;
    operationId: string;
    requestId: string | null;
    repoId: string | null;
    title: string;
    operationType: string;
    status: ActivityTaskStatus;
    /** 调用方显式声明该任务是否可取消（默认严格 false） */
    cancellableFlag: boolean;
    /** 后端是否已为该 operationId 注册真实取消令牌 */
    backendCancellable: boolean;
    cancelling: boolean;
    phase: string | null;
    percent: number | null;
    startedAtMs: number;
    finishedAtMs: number | null;
    lines: ActivityOutputLine[];
    truncatedLineCount: number;
    errorSummary: string | null;
    errorCode: CommandErrorCode | null;
    exitCode: number | null;
    lastStreamSeq: number;
    lineSeqCounter: number;
    onCancel: ActivityCancelHandler | null;
    cleanups: Set<() => void>;
    channels: Set<IpcChannelLike<IpcStreamFrame>>;
  }

  /**
   * 创建活动流与取消面板纯控制器：
   * - 支持多任务并发追踪、stdout/stderr/system 分流与实时追加；
   * - 全部输出与错误摘要强制经 redactActivityText 兜底脱敏；
   * - 任务进入终态（completed / failed / cancelled）或 dispose 时立即自动解绑全部订阅句柄，
   *   之后到达的任何迟到事件/输出一律严格忽略，绝不泄漏或污染其他任务。
   */
  export function createActivityController(
    options: ActivityControllerOptions = {},
  ): ActivityController {
    const maxLinesPerTask = Math.max(
      1,
      Math.floor(options.maxLinesPerTask ?? DEFAULT_MAX_LINES_PER_TASK),
    );
    const maxTasks = Math.max(1, Math.floor(options.maxTasks ?? DEFAULT_MAX_TASKS));
    const now = options.now ?? (() => Date.now());
    const defaultCancelHandler = options.onCancelTask ?? null;

    const tasksMap = new Map<string, InternalTaskEntry>();
    const taskOrder: string[] = [];
    const operationIndex = new Map<string, string>();
    const listeners = new Set<(state: ActivityControllerState) => void>();
    const selectionCleanups = new Set<() => void>();

    let selectedTaskId: string | null = null;
    let taskCounter = 0;
    let instanceCounter = 0;
    let disposed = false;

    /** 判断指定任务是否具备真实底层取消路径（禁止无 handler 或无真实后端取消路径的虚假取消） */
    function hasRealCancelPath(
      entry: InternalTaskEntry,
      hasOverrideHandler: boolean,
    ): boolean {
      if (hasOverrideHandler) {
        return true;
      }
      if (entry.onCancel !== null || defaultCancelHandler !== null) {
        return true;
      }
      if (
        entry.operationType === 'ai_generate' &&
        entry.requestId !== null &&
        entry.requestId.trim().length > 0
      ) {
        return true;
      }
      if (entry.backendCancellable && entry.operationId.trim().length > 0) {
        return true;
      }
      return false;
    }

    function canCancelTaskEntry(
      entry: InternalTaskEntry | undefined,
      hasOverrideHandler: boolean,
    ): boolean {
      if (disposed || !entry || isTerminalActivityStatus(entry.status)) {
        return false;
      }
      if (!entry.cancellableFlag || entry.cancelling) {
        return false;
      }
      return hasRealCancelPath(entry, hasOverrideHandler);
    }

    /** 释放跟随当前选中任务绑定的全部视图级监听句柄（切任务、选中任务终结或控制器销毁时调用） */
    function releaseSelectionCleanups(): void {
      if (selectionCleanups.size === 0) {
        return;
      }
      const pending = [...selectionCleanups];
      selectionCleanups.clear();
      for (const cleanup of pending) {
        try {
          cleanup();
        } catch {
          // 单个解绑抛错不阻断其余句柄释放
        }
      }
    }

    function toPublicRecord(entry: InternalTaskEntry): ActivityTaskRecord {
      const endMs = entry.finishedAtMs ?? now();
      const durationMs = Math.max(0, endMs - entry.startedAtMs);
      const terminal = isTerminalActivityStatus(entry.status);
      return {
        taskId: entry.taskId,
        operationId: entry.operationId,
        requestId: entry.requestId,
        repoId: entry.repoId,
        title: entry.title,
        operationType: entry.operationType,
        status: entry.status,
        cancellable: entry.cancellableFlag && hasRealCancelPath(entry, false),
        cancelling: entry.cancelling,
        phase: entry.phase,
        percent: entry.percent,
        startedAtMs: entry.startedAtMs,
        finishedAtMs: entry.finishedAtMs,
        durationMs,
        lines: [...entry.lines],
        truncatedLineCount: entry.truncatedLineCount,
        errorSummary: entry.errorSummary,
        errorCode: entry.errorCode,
        exitCode: entry.exitCode,
        subscriptionActive:
          !terminal && (entry.cleanups.size > 0 || entry.channels.size > 0),
      };
    }

    function countActiveSubscriptions(targetTaskId?: string): number {
      if (targetTaskId !== undefined) {
        const entry = tasksMap.get(targetTaskId);
        return entry ? entry.cleanups.size + entry.channels.size : 0;
      }
      let total = selectionCleanups.size;
      for (const entry of tasksMap.values()) {
        total += entry.cleanups.size + entry.channels.size;
      }
      return total;
    }

    function buildState(): ActivityControllerState {
      const tasks: ActivityTaskRecord[] = [];
      for (const id of taskOrder) {
        const entry = tasksMap.get(id);
        if (entry) {
          tasks.push(toPublicRecord(entry));
        }
      }
      return {
        tasks,
        selectedTaskId,
        summary: computeActivitySummary(tasks),
        activeSubscriptionCount: countActiveSubscriptions(),
        disposed,
      };
    }

    function notify(): void {
      const snapshot = buildState();
      for (const listener of [...listeners]) {
        listener(snapshot);
      }
    }

    /** 释放并清空单个任务绑定的全部流监听句柄与 Channel，幂等且异常隔离 */
    function releaseTaskSubscriptions(
      entry: InternalTaskEntry,
      cancelChannels: boolean,
    ): void {
      const cleanups = [...entry.cleanups];
      entry.cleanups.clear();
      for (const cleanup of cleanups) {
        try {
          cleanup();
        } catch {
          // 单个解绑回调抛错绝不阻断其余句柄释放
        }
      }

      const channels = [...entry.channels];
      entry.channels.clear();
      for (const channel of channels) {
        try {
          if (cancelChannels) {
            channel.cancel();
          } else {
            channel.dispose();
          }
        } catch {
          // Channel 释放幂等兜底
        }
      }
    }

    function pushSanitizedLine(
      entry: InternalTaskEntry,
      stream: ActivityOutputStream,
      rawText: string,
      seqOverride?: number,
      timestampMs?: number,
    ): boolean {
      const normalized = rawText.replace(/\r\n/g, '\n').replace(/\r/g, '\n');
      const splitLines = normalized.split('\n');
      if (splitLines.length > 1 && splitLines[splitLines.length - 1] === '') {
        splitLines.pop();
      }
      if (splitLines.length === 0) {
        return false;
      }

      const ts = timestampMs ?? now();
      for (const segment of splitLines) {
        entry.lineSeqCounter += 1;
        const seq =
          seqOverride !== undefined && Number.isFinite(seqOverride)
            ? seqOverride
            : entry.lineSeqCounter;
        const line: ActivityOutputLine = {
          id: `${entry.taskId}:line:${entry.lineSeqCounter}`,
          seq,
          stream,
          text: redactActivityText(segment),
          timestampMs: ts,
        };
        entry.lines.push(line);
      }

      if (entry.lines.length > maxLinesPerTask) {
        const overflow = entry.lines.length - maxLinesPerTask;
        entry.lines.splice(0, overflow);
        entry.truncatedLineCount += overflow;
      }

      return true;
    }

    function pruneOverflowTasks(): void {
      while (taskOrder.length > maxTasks) {
        // 优先裁剪最早的已终结历史任务，避免误裁正在运行中的活跃任务
        let removeIdx = -1;
        for (let i = taskOrder.length - 1; i >= 0; i -= 1) {
          const candidate = tasksMap.get(taskOrder[i]);
          if (candidate && isTerminalActivityStatus(candidate.status)) {
            removeIdx = i;
            break;
          }
        }
        if (removeIdx === -1) {
          break;
        }
        const [removedId] = taskOrder.splice(removeIdx, 1);
        const removed = tasksMap.get(removedId);
        if (removed) {
          releaseTaskSubscriptions(removed, false);
          if (operationIndex.get(removed.operationId) === removedId) {
            operationIndex.delete(removed.operationId);
          }
          tasksMap.delete(removedId);
          if (selectedTaskId === removedId) {
            selectedTaskId = taskOrder[0] ?? null;
          }
        }
      }
    }

    function startTask(input: StartActivityTaskInput): ActivityTaskRecord {
      taskCounter += 1;
      instanceCounter += 1;
      const instanceId = instanceCounter;
      const taskId =
        input.taskId && input.taskId.trim().length > 0
          ? input.taskId.trim()
          : `activity-task-${taskCounter}`;
      const operationId =
        input.operationId && input.operationId.trim().length > 0
          ? input.operationId.trim()
          : `op-activity-${taskCounter}`;

      // 若存在同 taskId 旧记录，先彻底释放旧句柄并立即清除旧 operationId 映射，杜绝旧操作迟到输出串入新任务
      const existing = tasksMap.get(taskId);
      if (existing) {
        releaseTaskSubscriptions(existing, false);
        if (operationIndex.get(existing.operationId) === taskId) {
          operationIndex.delete(existing.operationId);
        }
        const existingIdx = taskOrder.indexOf(taskId);
        if (existingIdx >= 0) {
          taskOrder.splice(existingIdx, 1);
        }
      }

      const entry: InternalTaskEntry = {
        instanceId,
        taskId,
        operationId,
        requestId: input.requestId ?? null,
        repoId: input.repoId ?? null,
        title: redactActivityText(input.title),
        operationType: input.operationType,
        status: 'running',
        cancellableFlag: input.cancellable === true,
        backendCancellable: input.backendCancellable === true,
        cancelling: false,
        phase: input.phase ? redactActivityText(input.phase) : null,
        percent: null,
        startedAtMs: input.startedAtMs ?? now(),
        finishedAtMs: null,
        lines: [],
        truncatedLineCount: 0,
        errorSummary: null,
        errorCode: null,
        exitCode: null,
        lastStreamSeq: 0,
        lineSeqCounter: 0,
        onCancel: input.onCancel ?? null,
        cleanups: new Set(),
        channels: new Set(),
      };

      tasksMap.set(taskId, entry);
      taskOrder.unshift(taskId);
      operationIndex.set(operationId, taskId);

      if (input.select !== false || selectedTaskId === null) {
        if (selectedTaskId !== taskId) {
          releaseSelectionCleanups();
        }
        selectedTaskId = taskId;
      }

      pruneOverflowTasks();
      notify();
      return toPublicRecord(entry);
    }

    function selectTask(taskId: string | null): boolean {
      if (taskId === null) {
        if (selectedTaskId === null) {
          return false;
        }
        releaseSelectionCleanups();
        selectedTaskId = null;
        notify();
        return true;
      }
      if (!tasksMap.has(taskId)) {
        return false;
      }
      if (selectedTaskId === taskId) {
        return true;
      }
      releaseSelectionCleanups();
      selectedTaskId = taskId;
      notify();
      return true;
    }

    function appendOutputForEntry(
      entry: InternalTaskEntry,
      input: AppendActivityOutputInput,
    ): boolean {
      if (disposed || isTerminalActivityStatus(entry.status)) {
        return false;
      }
      if (tasksMap.get(entry.taskId)?.instanceId !== entry.instanceId) {
        return false;
      }

      if (input.seq !== undefined) {
        if (!Number.isFinite(input.seq) || input.seq <= entry.lastStreamSeq) {
          return false;
        }
        entry.lastStreamSeq = input.seq;
      }

      const appended = pushSanitizedLine(
        entry,
        input.stream,
        input.text,
        input.seq,
        input.timestampMs,
      );
      if (appended) {
        notify();
      }
      return appended;
    }

    function appendOutput(taskId: string, input: AppendActivityOutputInput): boolean {
      if (disposed) {
        return false;
      }
      const entry = tasksMap.get(taskId);
      if (!entry) {
        return false;
      }
      return appendOutputForEntry(entry, input);
    }

    function updateProgress(
      taskId: string,
      progress: {
        phase?: string | null;
        percent?: number | null;
        message?: string | null;
        seq?: number;
      },
    ): boolean {
      if (disposed) {
        return false;
      }
      const entry = tasksMap.get(taskId);
      if (!entry || isTerminalActivityStatus(entry.status)) {
        return false;
      }

      if (progress.seq !== undefined) {
        if (!Number.isFinite(progress.seq) || progress.seq <= entry.lastStreamSeq) {
          return false;
        }
        entry.lastStreamSeq = progress.seq;
      }

      if (progress.phase !== undefined) {
        entry.phase = progress.phase !== null ? redactActivityText(progress.phase) : null;
      }
      if (progress.percent !== undefined) {
        entry.percent =
          progress.percent !== null && Number.isFinite(progress.percent)
            ? Math.min(100, Math.max(0, Math.round(progress.percent)))
            : null;
      }
      if (progress.message && progress.message.trim().length > 0) {
        pushSanitizedLine(entry, 'system', progress.message, progress.seq);
      }

      notify();
      return true;
    }

    function finalizeTask(
      entry: InternalTaskEntry,
      nextStatus: Exclude<ActivityTaskStatus, 'running'>,
      optionsFinal: {
        errorSummary?: string | null;
        errorCode?: CommandErrorCode | null;
        exitCode?: number | null;
        systemMessage?: string | null;
        stderrText?: string | null;
        finishedAtMs?: number;
      },
    ): boolean {
      if (isTerminalActivityStatus(entry.status)) {
        return false;
      }

      if (optionsFinal.stderrText && optionsFinal.stderrText.trim().length > 0) {
        pushSanitizedLine(entry, 'stderr', optionsFinal.stderrText);
      }
      if (optionsFinal.systemMessage && optionsFinal.systemMessage.trim().length > 0) {
        pushSanitizedLine(entry, 'system', optionsFinal.systemMessage);
      }

      entry.status = nextStatus;
      entry.cancelling = false;
      entry.finishedAtMs = optionsFinal.finishedAtMs ?? now();
      if (optionsFinal.exitCode !== undefined) {
        entry.exitCode = optionsFinal.exitCode;
      }
      if (optionsFinal.errorCode !== undefined) {
        entry.errorCode = optionsFinal.errorCode;
      }
      if (optionsFinal.errorSummary !== undefined) {
        entry.errorSummary =
          optionsFinal.errorSummary !== null
            ? redactActivityText(optionsFinal.errorSummary)
            : null;
      }
      if (nextStatus === 'completed') {
        entry.percent = 100;
      }

      // 终态立即自动解绑该任务全部流监听与 Channel 句柄，杜绝泄漏与迟到事件回流
      releaseTaskSubscriptions(entry, nextStatus === 'cancelled');
      if (selectedTaskId === entry.taskId) {
        releaseSelectionCleanups();
      }
      notify();
      return true;
    }

    function completeTask(
      taskId: string,
      opts?: { message?: string | null; exitCode?: number | null; finishedAtMs?: number },
    ): boolean {
      const entry = tasksMap.get(taskId);
      if (!entry) {
        return false;
      }
      return finalizeTask(entry, 'completed', {
        exitCode: opts?.exitCode ?? 0,
        systemMessage: opts?.message ?? null,
        finishedAtMs: opts?.finishedAtMs,
      });
    }

    function failTask(
      taskId: string,
      error: CommandError | string | unknown,
      opts?: { exitCode?: number | null; finishedAtMs?: number },
    ): boolean {
      const entry = tasksMap.get(taskId);
      if (!entry) {
        return false;
      }
      const normalized = redactCommandError(normalizeCommandError(error));
      const stderrText = extractStderrFromError(normalized);
      const exitCode = opts?.exitCode ?? extractExitCodeFromError(normalized);
      return finalizeTask(entry, 'failed', {
        errorCode: normalized.code,
        errorSummary: normalized.message,
        exitCode,
        stderrText,
        finishedAtMs: opts?.finishedAtMs,
      });
    }

    function markCancelled(
      taskId: string,
      opts?: {
        message?: string | null;
        finishedAtMs?: number;
        stateVersion?: number | null;
      },
    ): boolean {
      const entry = tasksMap.get(taskId);
      if (!entry) {
        return false;
      }
      const defaultMessage =
        typeof opts?.stateVersion === 'number' && Number.isFinite(opts.stateVersion)
          ? `操作已取消，仓库状态已重扫 (state v${opts.stateVersion})`
          : '操作已取消';
      return finalizeTask(entry, 'cancelled', {
        errorCode: 'Cancelled',
        systemMessage: opts?.message ?? defaultMessage,
        finishedAtMs: opts?.finishedAtMs,
      });
    }

    function ingestStreamFrame(taskId: string, frame: IpcStreamFrame): boolean {
      if (disposed) {
        return false;
      }
      const entry = tasksMap.get(taskId);
      if (!entry || isTerminalActivityStatus(entry.status)) {
        return false;
      }

      // 严格校验 operationId 与已绑定 requestId，防止跨任务串流污染
      if (frame.operationId !== entry.operationId) {
        return false;
      }
      if (entry.requestId !== null) {
        const frameRequestId =
          'requestId' in frame && typeof frame.requestId === 'string'
            ? frame.requestId
            : null;
        if (frame.kind === 'progress') {
          // progress 帧允许省略 requestId；一旦携带则必须精确匹配
          if (frameRequestId !== null && frameRequestId !== entry.requestId) {
            return false;
          }
        } else if (frameRequestId !== entry.requestId) {
          return false;
        }
      }

      if (!Number.isFinite(frame.seq) || frame.seq <= entry.lastStreamSeq) {
        return false;
      }
      entry.lastStreamSeq = frame.seq;

      switch (frame.kind) {
        case 'progress':
          entry.phase = redactActivityText(frame.phase);
          entry.percent =
            frame.percent !== null && Number.isFinite(frame.percent)
              ? Math.min(100, Math.max(0, Math.round(frame.percent)))
              : entry.percent;
          if (frame.message && frame.message.trim().length > 0) {
            pushSanitizedLine(entry, 'system', frame.message, frame.seq);
          }
          notify();
          return true;

        case 'delta':
          if (frame.chunk.length > 0) {
            pushSanitizedLine(entry, 'stdout', frame.chunk, frame.seq);
            notify();
          }
          return true;

        case 'completed':
          return finalizeTask(entry, 'completed', {
            exitCode: 0,
            systemMessage: `操作已完成 (state v${frame.stateVersion})`,
          });

        case 'failed': {
          const normalized = redactCommandError(normalizeCommandError(frame.error));
          return finalizeTask(entry, 'failed', {
            errorCode: normalized.code,
            errorSummary: normalized.message,
            exitCode: extractExitCodeFromError(normalized),
            stderrText: extractStderrFromError(normalized),
          });
        }

        case 'cancelled':
          return finalizeTask(entry, 'cancelled', {
            errorCode: 'Cancelled',
            systemMessage: '操作已取消',
          });
      }
    }

    function ingestHookOutputEvent(
      envelope: IpcEventEnvelope<ActivityHookOutputPayload>,
    ): boolean {
      if (disposed) {
        return false;
      }
      const payload = envelope.payload;
      if (
        payload === null ||
        payload === undefined ||
        typeof payload !== 'object' ||
        typeof payload.operationId !== 'string' ||
        typeof payload.line !== 'string' ||
        typeof payload.seq !== 'number'
      ) {
        return false;
      }
      const taskId = operationIndex.get(payload.operationId);
      if (!taskId) {
        return false;
      }
      const entry = tasksMap.get(taskId);
      if (!entry || isTerminalActivityStatus(entry.status)) {
        return false;
      }
      // 同时核对当前任务实例真实 operationId 与仓库归属，彻底隔离同 taskId 替换后的旧操作迟到输出
      if (entry.operationId !== payload.operationId) {
        return false;
      }
      if (
        envelope.repoId !== null &&
        envelope.repoId !== undefined &&
        envelope.repoId !== payload.repoId
      ) {
        return false;
      }
      if (entry.repoId !== null && payload.repoId !== entry.repoId) {
        return false;
      }

      // 优先采信后端或事件载荷显式携带的 stream 类型，避免把 "0 failed" 等汇总误判为 stderr
      const explicitStream = Reflect.get(payload, 'stream');
      const stream: ActivityOutputStream =
        explicitStream === 'stdout' ||
        explicitStream === 'stderr' ||
        explicitStream === 'system'
          ? explicitStream
          : inferFallbackHookStream(payload.line);

      return appendOutputForEntry(entry, {
        stream,
        text: payload.line,
        seq: payload.seq,
      });
    }

    function bindTaskCleanupForInstance(
      entry: InternalTaskEntry,
      cleanup: () => void,
    ): () => void {
      if (
        disposed ||
        isTerminalActivityStatus(entry.status) ||
        tasksMap.get(entry.taskId)?.instanceId !== entry.instanceId
      ) {
        // 若任务已终结、已被新实例替换或控制器已销毁，立即执行清理绝不悬挂泄漏
        try {
          cleanup();
        } catch {
          // 忽略单次清理错误
        }
        return () => {};
      }

      let released = false;
      const wrappedCleanup = (): void => {
        if (released) {
          return;
        }
        released = true;
        entry.cleanups.delete(wrappedCleanup);
        cleanup();
      };

      entry.cleanups.add(wrappedCleanup);
      notify();

      return () => {
        if (!released) {
          wrappedCleanup();
          notify();
        }
      };
    }

    function bindTaskCleanup(taskId: string, cleanup: () => void): () => void {
      const entry = tasksMap.get(taskId);
      if (disposed || !entry || isTerminalActivityStatus(entry.status)) {
        try {
          cleanup();
        } catch {
          // 忽略单次清理错误
        }
        return () => {};
      }
      return bindTaskCleanupForInstance(entry, cleanup);
    }

    /** 绑定跟随当前选中任务生命周期的视图级清理句柄（切换任务、选中任务进入终态或控制器销毁时自动解绑） */
    function bindSelectionCleanup(cleanup: () => void): () => void {
      const currentSelected = selectedTaskId !== null ? tasksMap.get(selectedTaskId) : null;
      if (disposed || !currentSelected || isTerminalActivityStatus(currentSelected.status)) {
        try {
          cleanup();
        } catch {
          // 忽略单次清理错误
        }
        return () => {};
      }

      let released = false;
      const wrappedCleanup = (): void => {
        if (released) {
          return;
        }
        released = true;
        selectionCleanups.delete(wrappedCleanup);
        cleanup();
      };

      selectionCleanups.add(wrappedCleanup);
      notify();

      return () => {
        if (!released) {
          wrappedCleanup();
          notify();
        }
      };
    }

    function attachIpcChannel(
      taskId: string,
      channel: IpcChannelLike<IpcStreamFrame>,
    ): () => void {
      const entry = tasksMap.get(taskId);
      if (disposed || !entry || isTerminalActivityStatus(entry.status)) {
        channel.dispose();
        return () => {};
      }

      entry.channels.add(channel);
      notify();

      let detached = false;
      return () => {
        if (detached) {
          return;
        }
        detached = true;
        entry.channels.delete(channel);
        channel.dispose();
        notify();
      };
    }

    async function subscribeTaskIpcEvent<T = unknown>(
      taskId: string,
      eventName: string,
      handler: (envelope: IpcEventEnvelope<T>) => void,
    ): Promise<() => void> {
      const entry = tasksMap.get(taskId);
      if (disposed || !entry || isTerminalActivityStatus(entry.status)) {
        return () => {};
      }

      const capturedInstanceId = entry.instanceId;
      const capturedOperationId = entry.operationId;
      const capturedRepoId = entry.repoId;

      const unlisten: UnlistenFn = await listenIpcEvent<T>(eventName, (envelope) => {
        const current = tasksMap.get(taskId);
        if (
          disposed ||
          !current ||
          current.instanceId !== capturedInstanceId ||
          current.operationId !== capturedOperationId ||
          isTerminalActivityStatus(current.status)
        ) {
          return;
        }
        // 同时核对仓库归属与载荷 operationId，拒绝异仓或旧操作迟到输出
        if (
          capturedRepoId !== null &&
          envelope.repoId !== null &&
          envelope.repoId !== undefined &&
          envelope.repoId !== capturedRepoId
        ) {
          return;
        }
        if (envelope.payload !== null && typeof envelope.payload === 'object') {
          const payloadOpId = Reflect.get(envelope.payload, 'operationId');
          if (typeof payloadOpId === 'string' && payloadOpId !== capturedOperationId) {
            return;
          }
          const payloadRepoId = Reflect.get(envelope.payload, 'repoId');
          if (
            capturedRepoId !== null &&
            typeof payloadRepoId === 'string' &&
            payloadRepoId !== capturedRepoId
          ) {
            return;
          }
        }
        handler(envelope);
      });

      // await 期间任务可能已进入终态、被同 taskId 新实例替换或控制器已销毁，严格复检并立即解绑
      const afterEntry = tasksMap.get(taskId);
      if (
        disposed ||
        !afterEntry ||
        afterEntry.instanceId !== capturedInstanceId ||
        afterEntry.operationId !== capturedOperationId ||
        isTerminalActivityStatus(afterEntry.status)
      ) {
        unlisten();
        return () => {};
      }

      return bindTaskCleanupForInstance(afterEntry, unlisten);
    }

    async function requestCancel(
      taskId: string,
      overrideHandler?: ActivityCancelHandler,
    ): Promise<boolean> {
      if (disposed) {
        return false;
      }
      const entry = tasksMap.get(taskId);
      if (!canCancelTaskEntry(entry, overrideHandler !== undefined) || !entry) {
        return false;
      }

      const capturedInstanceId = entry.instanceId;
      const handler = overrideHandler ?? entry.onCancel ?? defaultCancelHandler;
      const hasAiBackendCancel =
        entry.operationType === 'ai_generate' &&
        entry.requestId !== null &&
        entry.requestId.trim().length > 0;
      const hasOperationBackendCancel =
        entry.backendCancellable && entry.operationId.trim().length > 0;

      // 双重守卫：无真实取消回调且无真实后端取消路径时严禁进入 cancelling 或虚假取消
      if (handler === null && !hasAiBackendCancel && !hasOperationBackendCancel) {
        return false;
      }

      entry.cancelling = true;
      pushSanitizedLine(entry, 'system', '正在取消操作...');
      notify();

      const snapshotBeforeCancel = toPublicRecord(entry);

      try {
        if (handler !== null) {
          await handler(snapshotBeforeCancel);
        } else if (hasAiBackendCancel && entry.requestId !== null) {
          await invokeCommand(IPC_COMMANDS.AI_CANCEL_GENERATION, {
            requestId: entry.requestId,
          });
        } else if (hasOperationBackendCancel) {
          await invokeCancelBackendOperation(entry.operationId, entry.repoId);
        }
      } catch (err) {
        const current = tasksMap.get(taskId);
        if (
          current &&
          current.instanceId === capturedInstanceId &&
          !isTerminalActivityStatus(current.status)
        ) {
          const normalized = redactCommandError(normalizeCommandError(err));
          current.cancelling = false;
          pushSanitizedLine(
            current,
            'stderr',
            `取消操作失败 [${normalized.code}]: ${normalized.message}`,
          );
          notify();
        }
        return false;
      }

      // 绝不在此处虚假 finalizeTask(..., 'cancelled')：
      // 保持 cancelling 中间态与监听绑定，等待底层真实终态及仓库状态重扫完成后再正式收口解绑。
      return true;
    }

    function clearFinishedTasks(): number {
      let removedCount = 0;
      for (let i = taskOrder.length - 1; i >= 0; i -= 1) {
        const id = taskOrder[i];
        const entry = tasksMap.get(id);
        if (entry && isTerminalActivityStatus(entry.status)) {
          releaseTaskSubscriptions(entry, false);
          if (operationIndex.get(entry.operationId) === id) {
            operationIndex.delete(entry.operationId);
          }
          tasksMap.delete(id);
          taskOrder.splice(i, 1);
          removedCount += 1;
        }
      }

      if (selectedTaskId !== null && !tasksMap.has(selectedTaskId)) {
        selectedTaskId = taskOrder[0] ?? null;
      }
      if (removedCount > 0) {
        notify();
      }
      return removedCount;
    }

    function dispose(): void {
      if (disposed) {
        return;
      }
      disposed = true;
      releaseSelectionCleanups();
      for (const entry of tasksMap.values()) {
        releaseTaskSubscriptions(entry, entry.status === 'running');
      }
      notify();
      listeners.clear();
    }

    return {
      getState: buildState,
      getTask(taskId: string): ActivityTaskRecord | null {
        const entry = tasksMap.get(taskId);
        return entry ? toPublicRecord(entry) : null;
      },
      getTaskByOperationId(operationId: string): ActivityTaskRecord | null {
        const taskId = operationIndex.get(operationId);
        if (!taskId) {
          return null;
        }
        const entry = tasksMap.get(taskId);
        return entry ? toPublicRecord(entry) : null;
      },
      getSelectedTask(): ActivityTaskRecord | null {
        if (selectedTaskId === null) {
          return null;
        }
        const entry = tasksMap.get(selectedTaskId);
        return entry ? toPublicRecord(entry) : null;
      },
      getSummary(): ActivityTaskSummary {
        return buildState().summary;
      },
      getActiveSubscriptionCount: countActiveSubscriptions,
      canCancel(taskId: string, hasOverrideHandler = false): boolean {
        return canCancelTaskEntry(tasksMap.get(taskId), hasOverrideHandler);
      },
      subscribe(listener: (state: ActivityControllerState) => void): () => void {
        listeners.add(listener);
        return () => {
          listeners.delete(listener);
        };
      },
      startTask,
      selectTask,
      appendOutput,
      updateProgress,
      ingestStreamFrame,
      ingestHookOutputEvent,
      bindTaskCleanup,
      bindSelectionCleanup,
      attachIpcChannel,
      subscribeTaskIpcEvent,
      completeTask,
      failTask,
      markCancelled,
      requestCancel,
      clearFinishedTasks,
      dispose,
    };
  }

  /** 导出后端 Hook 输出事件名以便测试与上层统一消费 */
  export const ACTIVITY_COMMIT_HOOK_EVENT = REPO_COMMIT_HOOK_OUTPUT_EVENT;
</script>

<script lang="ts">
  // 实时活动输出与取消面板：非模态停靠抽屉、stdout/stderr/system 分色日志、凭据兜底脱敏、多任务切换与终态自动解绑
  import { onDestroy } from 'svelte';

  interface ActivityProps {
    /** 可注入共享活动控制器实例；缺省时由面板内部维护独立控制器 */
    controller?: ActivityController;
    /** 面板展开状态（非模态展示，关闭时不渲染拦截层） */
    open?: boolean;
    /** 面板 DOM 标识，供工具栏按钮 aria-controls 关联 */
    panelId?: string;
    /** 可选受控当前查看任务 ID */
    selectedTaskId?: string | null;
    /** 是否自动订阅后端提交 Hook 实时输出事件（默认 true，组件卸载时立即解绑） */
    listenCommitHookEvents?: boolean;
    /** 卸载时是否销毁控制器（外部传入控制器默认 false，内部自建默认 true） */
    disposeOnUnmount?: boolean;
    /** 点击关闭/收起面板回调 */
    onClose?: () => void;
    /** 切换查看历史或并发任务回调 */
    onSelectTask?: (taskId: string) => void;
    /** 点击取消操作按钮回调 */
    onCancelTask?: ActivityCancelHandler;
  }

  let {
    controller,
    open = true,
    panelId = 'turret-activity-panel',
    selectedTaskId = undefined,
    listenCommitHookEvents = true,
    disposeOnUnmount,
    onClose,
    onSelectTask,
    onCancelTask,
  }: ActivityProps = $props();

  const fallbackController = createActivityController();
  const activeController = $derived<ActivityController>(controller ?? fallbackController);

  let stateVersionTick = $state<number>(0);

  // 订阅活动控制器状态变更；切换控制器或卸载时立即解绑旧监听
  $effect(() => {
    const target = activeController;
    const unsubscribe = target.subscribe(() => {
      stateVersionTick += 1;
    });

    return () => {
      unsubscribe();
    };
  });

  // 组件真正卸载时按策略销毁控制器，防止动态切换 props 误销毁复用控制器
  onDestroy(() => {
    const shouldDispose = disposeOnUnmount ?? (controller === undefined);
    if (shouldDispose) {
      activeController.dispose();
    }
  });

  // 挂载后端 Hook 实时输出流监听；卸载或禁用时立即释放防止泄漏
  $effect(() => {
    if (!listenCommitHookEvents) {
      return;
    }
    const target = activeController;
    let active = true;
    let unlisten: UnlistenFn | null = null;

    void listenIpcEvent<ActivityHookOutputPayload>(ACTIVITY_COMMIT_HOOK_EVENT, (envelope) => {
      if (!active) {
        return;
      }
      target.ingestHookOutputEvent(envelope);
    })
      .then((fn) => {
        if (!active) {
          fn();
          return;
        }
        unlisten = fn;
      })
      .catch(() => {
        // 非 Tauri 或注册异常时静默兜底，防止未处理 Promise 拒绝
      });

    return () => {
      active = false;
      unlisten?.();
      unlisten = null;
    };
  });

  const controllerState = $derived.by<ActivityControllerState>(() => {
    void stateVersionTick;
    return activeController.getState();
  });

  const effectiveSelectedTask = $derived.by<ActivityTaskRecord | null>(() => {
    const tasks = controllerState.tasks;
    if (tasks.length === 0) {
      return null;
    }
    const preferredId =
      selectedTaskId !== undefined ? selectedTaskId : controllerState.selectedTaskId;
    if (preferredId !== null) {
      const matched = tasks.find((task) => task.taskId === preferredId);
      if (matched) {
        return matched;
      }
    }
    return tasks[0] ?? null;
  });

  const hasFinishedTasks = $derived<boolean>(
    controllerState.tasks.some((task) => isTerminalActivityStatus(task.status)),
  );

  const canCancelSelected = $derived<boolean>(
    effectiveSelectedTask !== null &&
      activeController.canCancel(
        effectiveSelectedTask.taskId,
        Boolean(onCancelTask),
      ),
  );

  const showCancelSelectedButton = $derived<boolean>(
    effectiveSelectedTask !== null &&
      effectiveSelectedTask.status === 'running' &&
      (canCancelSelected || effectiveSelectedTask.cancelling),
  );

  function handleSelectTask(taskId: string): void {
    activeController.selectTask(taskId);
    onSelectTask?.(taskId);
  }

  function handleCancelClick(): void {
    if (!effectiveSelectedTask || !canCancelSelected) {
      return;
    }
    void activeController.requestCancel(effectiveSelectedTask.taskId, onCancelTask);
  }

  function handleClearFinished(): void {
    activeController.clearFinishedTasks();
  }
</script>

{#if open}
  <div
    id={panelId}
    class="activity-drawer"
    role="region"
    aria-label="实时活动输出与取消面板"
    data-testid="activity-panel"
    data-non-modal="true"
    data-modal="false"
    data-running-count={controllerState.summary.runningCount}
    data-failed-count={controllerState.summary.failedCount}
    data-active-subscriptions={controllerState.activeSubscriptionCount}
  >
    <header class="activity-header">
      <div class="activity-header-left">
        <strong class="activity-heading">活动输出</strong>
        <span
          class={[
            'activity-badge',
            controllerState.summary.hasRunning && 'activity-badge-running',
            !controllerState.summary.hasRunning &&
              controllerState.summary.hasFailure &&
              'activity-badge-failed',
          ]}
          data-testid="activity-summary-badge"
          aria-live="polite"
        >
          {#if controllerState.summary.hasRunning}
            运行中 {controllerState.summary.runningCount}
          {:else if controllerState.summary.hasFailure}
            失败 {controllerState.summary.failedCount}
          {:else}
            空闲
          {/if}
        </span>
        <span class="activity-non-modal-hint" data-testid="activity-non-modal-hint">
          非阻塞面板 · 进行中可继续浏览与选择工作区文件
        </span>
      </div>

      <div class="activity-header-actions">
        {#if hasFinishedTasks}
          <button
            type="button"
            class="activity-btn"
            data-testid="activity-clear-finished-button"
            onclick={handleClearFinished}
          >
            清理已完成
          </button>
        {/if}

        {#if onClose}
          <button
            type="button"
            class="activity-btn"
            data-testid="activity-close-button"
            aria-label="收起活动输出面板"
            onclick={onClose}
          >
            收起
          </button>
        {/if}
      </div>
    </header>

    <div class="activity-body">
      {#if controllerState.tasks.length === 0}
        <p class="activity-empty" data-testid="activity-empty-state">
          暂无活动记录。打开仓库、刷新或执行提交钩子时将在此实时展示输出。
        </p>
      {:else}
        <!-- 左侧任务列表：支持多任务并发与历史切换查看 -->
        <aside
          class="activity-task-list"
          aria-label="活动任务列表"
          data-testid="activity-task-list"
        >
          {#each controllerState.tasks as task (task.taskId)}
            <button
              type="button"
              class={[
                'activity-task-item',
                effectiveSelectedTask?.taskId === task.taskId && 'activity-task-item-selected',
              ]}
              data-testid={`activity-task-item-${task.taskId}`}
              data-task-id={task.taskId}
              data-task-status={task.status}
              data-task-cancelling={task.cancelling ? 'true' : 'false'}
              aria-current={effectiveSelectedTask?.taskId === task.taskId ? 'true' : undefined}
              onclick={() => handleSelectTask(task.taskId)}
            >
              <div class="task-item-top">
                <span class="task-item-title">{task.title}</span>
                <span
                  class={['status-pill', `status-pill-${task.status}`]}
                  data-testid={`activity-task-status-${task.taskId}`}
                >
                  {task.status === 'running' && task.cancelling
                    ? '正在取消'
                    : getActivityStatusLabel(task.status)}
                </span>
              </div>
              <div class="task-item-meta">
                <span class="task-op-type">{task.operationType}</span>
                <span class="task-duration">{formatActivityDuration(task.durationMs)}</span>
              </div>
            </button>
          {/each}
        </aside>

        <!-- 右侧选中任务详情、状态徽章、取消按钮与分色实时日志流 -->
        {#if effectiveSelectedTask}
          <div
            class="activity-detail"
            data-testid="activity-detail"
            data-selected-task-id={effectiveSelectedTask.taskId}
            data-selected-task-status={effectiveSelectedTask.status}
            data-selected-task-cancelling={effectiveSelectedTask.cancelling ? 'true' : 'false'}
          >
            <div class="activity-detail-bar">
              <div class="detail-title-group">
                <strong class="detail-title" data-testid="activity-detail-title">
                  {effectiveSelectedTask.title}
                </strong>
                <span class="detail-op-chip" data-testid="activity-detail-operation-type">
                  {effectiveSelectedTask.operationType}
                </span>
                <span
                  class={['status-pill', `status-pill-${effectiveSelectedTask.status}`]}
                  data-testid="activity-detail-status"
                >
                  {effectiveSelectedTask.status === 'running' &&
                  effectiveSelectedTask.cancelling
                    ? '正在取消'
                    : getActivityStatusLabel(effectiveSelectedTask.status)}
                </span>
                <span class="detail-duration" data-testid="activity-detail-duration">
                  耗时 {formatActivityDuration(effectiveSelectedTask.durationMs)}
                </span>
                {#if effectiveSelectedTask.phase}
                  <span class="detail-phase" data-testid="activity-detail-phase">
                    {effectiveSelectedTask.phase}
                    {#if effectiveSelectedTask.percent !== null}
                      ({effectiveSelectedTask.percent}%)
                    {/if}
                  </span>
                {/if}
              </div>

              {#if showCancelSelectedButton}
                <button
                  type="button"
                  class="activity-btn activity-btn-danger"
                  data-testid="activity-cancel-button"
                  disabled={!canCancelSelected}
                  aria-disabled={!canCancelSelected ? 'true' : undefined}
                  aria-busy={effectiveSelectedTask.cancelling ? 'true' : undefined}
                  title={effectiveSelectedTask.cancelling
                    ? '正在请求取消操作，请等待底层操作完成并重扫状态'
                    : '取消当前正在执行的操作'}
                  onclick={handleCancelClick}
                >
                  {effectiveSelectedTask.cancelling ? '正在取消...' : '取消操作'}
                </button>
              {/if}
            </div>

            {#if effectiveSelectedTask.errorSummary}
              <div
                class="activity-error-banner"
                role="alert"
                data-testid="activity-error-summary"
                data-error-code={effectiveSelectedTask.errorCode ?? ''}
              >
                {#if effectiveSelectedTask.errorCode}
                  <strong class="error-code">[{effectiveSelectedTask.errorCode}]</strong>
                {/if}
                <span>{effectiveSelectedTask.errorSummary}</span>
              </div>
            {/if}

            {#if effectiveSelectedTask.truncatedLineCount > 0}
              <p class="activity-truncated-note" data-testid="activity-truncated-note">
                已省略更早的 {effectiveSelectedTask.truncatedLineCount} 行输出以保护内存
              </p>
            {/if}

            <div
              class="activity-log-viewport activity-log-selectable"
              role="log"
              aria-live="polite"
              aria-label="实时命令与钩子输出日志"
              data-testid="activity-log-viewport"
            >
              {#if effectiveSelectedTask.lines.length === 0}
                <p class="activity-log-empty" data-testid="activity-log-empty">
                  {effectiveSelectedTask.status === 'running'
                    ? '等待输出流到达...'
                    : '本次操作未产生终端输出。'}
                </p>
              {:else}
                {#each effectiveSelectedTask.lines as line (line.id)}
                  <div
                    class={['activity-log-line', `activity-log-line-${line.stream}`]}
                    data-testid="activity-log-line"
                    data-stream={line.stream}
                    data-seq={line.seq}
                  >
                    <span class="log-stream-tag">{line.stream}</span>
                    <span class="log-line-text">{line.text}</span>
                  </div>
                {/each}
              {/if}
            </div>
          </div>
        {/if}
      {/if}
    </div>
  </div>
{/if}

<style>
  .activity-drawer {
    display: flex;
    flex-direction: column;
    width: 100%;
    max-height: calc(var(--toolbar-height) * 6);
    background: var(--bg-panel);
    color: var(--text-primary);
    border-top: var(--space-hairline) solid var(--border-strong);
    font-family: var(--font-sans);
    font-size: var(--font-size-sm);
    line-height: var(--line-height-base);
    flex-shrink: 0;
  }

  .activity-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    padding: var(--space-1) var(--space-3);
    background: var(--bg-toolbar);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
  }

  .activity-header-left,
  .activity-header-actions {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    min-width: 0;
  }

  .activity-heading {
    font-size: var(--font-size-sm);
    font-weight: 600;
    white-space: nowrap;
  }

  .activity-badge {
    display: inline-flex;
    align-items: center;
    padding: 0 var(--space-2);
    border-radius: var(--radius-pill);
    background: var(--bg-surface);
    color: var(--text-secondary);
    font-size: var(--font-size-xs);
    font-weight: 600;
    white-space: nowrap;
  }

  .activity-badge-running {
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
  }

  .activity-badge-failed {
    background: var(--status-error-bg);
    color: var(--status-error-text);
  }

  .activity-non-modal-hint {
    color: var(--text-muted);
    font-size: var(--font-size-xs);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .activity-btn {
    padding: var(--space-half) var(--space-2);
    border: var(--space-hairline) solid var(--border-strong);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    font-weight: 500;
    cursor: pointer;
    white-space: nowrap;
  }

  .activity-btn:hover:not(:disabled) {
    background: var(--bg-surface-hover);
  }

  .activity-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .activity-btn:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }

  .activity-btn-danger {
    background: var(--status-error-bg);
    color: var(--status-error-text);
    border-color: var(--status-error-text);
  }

  .activity-body {
    display: flex;
    flex: 1;
    min-height: var(--composer-min-height);
    overflow: hidden;
  }

  .activity-empty {
    margin: 0;
    padding: var(--space-3);
    color: var(--text-muted);
    font-size: var(--font-size-sm);
  }

  .activity-task-list {
    width: var(--sidebar-width);
    min-width: var(--sidebar-min-width);
    border-right: var(--space-hairline) solid var(--border-subtle);
    background: var(--bg-sidebar);
    overflow-y: auto;
    display: flex;
    flex-direction: column;
    gap: var(--space-half);
    padding: var(--space-1);
    flex-shrink: 0;
  }

  .activity-task-item {
    display: flex;
    flex-direction: column;
    gap: var(--space-half);
    width: 100%;
    text-align: left;
    padding: var(--space-1) var(--space-2);
    border: var(--space-hairline) solid transparent;
    border-radius: var(--radius-sm);
    background: transparent;
    color: var(--text-primary);
    cursor: pointer;
  }

  .activity-task-item:hover {
    background: var(--bg-surface-hover);
  }

  .activity-task-item:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .activity-task-item-selected {
    background: var(--bg-selected);
    border-color: var(--accent-primary);
  }

  .task-item-top,
  .task-item-meta {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-1);
  }

  .task-item-title {
    font-size: var(--font-size-xs);
    font-weight: 600;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .task-item-meta {
    font-size: var(--font-size-xs);
    color: var(--text-muted);
    font-family: var(--font-mono);
  }

  .task-op-type,
  .task-duration {
    white-space: nowrap;
  }

  .activity-detail {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: column;
    overflow: hidden;
  }

  .activity-detail-bar {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    padding: var(--space-1) var(--space-3);
    background: var(--bg-surface);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
  }

  .detail-title-group {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-2);
    min-width: 0;
  }

  .detail-title {
    font-size: var(--font-size-sm);
    font-weight: 600;
  }

  .detail-op-chip {
    padding: 0 var(--space-1);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-panel);
    color: var(--text-secondary);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
  }

  .detail-duration,
  .detail-phase {
    color: var(--text-secondary);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
  }

  .status-pill {
    display: inline-flex;
    align-items: center;
    padding: 0 var(--space-2);
    border-radius: var(--radius-pill);
    font-size: var(--font-size-xs);
    font-weight: 600;
    white-space: nowrap;
  }

  .status-pill-running {
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
  }

  .status-pill-completed {
    background: var(--status-success-bg);
    color: var(--status-success-text);
  }

  .status-pill-failed {
    background: var(--status-error-bg);
    color: var(--status-error-text);
  }

  .status-pill-cancelled {
    background: var(--bg-surface-hover);
    color: var(--text-secondary);
  }

  .activity-error-banner {
    display: flex;
    align-items: baseline;
    gap: var(--space-1);
    padding: var(--space-1) var(--space-3);
    background: var(--status-error-bg);
    color: var(--status-error-text);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
    font-size: var(--font-size-xs);
  }

  .error-code {
    font-family: var(--font-mono);
    white-space: nowrap;
  }

  .activity-truncated-note {
    margin: 0;
    padding: var(--space-half) var(--space-3);
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
    font-size: var(--font-size-xs);
  }

  .activity-log-viewport {
    flex: 1;
    overflow-y: auto;
    padding: var(--space-2) var(--space-3);
    background: var(--bg-panel);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    display: flex;
    flex-direction: column;
    gap: var(--space-half);
  }

  .activity-log-selectable {
    user-select: text;
    -webkit-user-select: text;
  }

  .activity-log-empty {
    margin: 0;
    color: var(--text-muted);
    font-family: var(--font-sans);
  }

  .activity-log-line {
    display: flex;
    align-items: flex-start;
    gap: var(--space-2);
    padding: var(--space-half) var(--space-1);
    border-radius: var(--radius-sm);
    word-break: break-word;
    white-space: pre-wrap;
  }

  .activity-log-line-stdout {
    color: var(--text-primary);
    background: transparent;
  }

  .activity-log-line-stderr {
    color: var(--status-error-text);
    background: var(--status-error-bg);
  }

  .activity-log-line-system {
    color: var(--text-secondary);
    background: var(--bg-surface);
  }

  .log-stream-tag {
    text-transform: uppercase;
    font-weight: 600;
    color: var(--text-muted);
    flex-shrink: 0;
  }

  .activity-log-line-stderr .log-stream-tag {
    color: var(--status-error-text);
  }

  .log-line-text {
    flex: 1;
    min-width: 0;
  }
</style>
