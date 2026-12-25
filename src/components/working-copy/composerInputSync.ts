// Working Copy 提交表单原生撤销栈保护、正文折叠摘要与 Git Hook 阶段诊断提取纯逻辑
import type { CommandError } from '$lib/ipc';

/** 支持 value 读写的最小文本输入元素抽象（兼容 HTMLInputElement、HTMLTextAreaElement 与测试替身） */
export interface TextInputValueTarget {
  value: string;
}

/** 识别到的 Git Hook 拒绝阶段结构化摘要 */
export interface HookStageDiagnosticInfo {
  /** 标准 Git Hook 阶段标识符（如 pre-commit / commit-msg / prepare-commit-msg / post-commit） */
  stage: string;
  /** 面向用户的中文阶段标签 */
  label: string;
  /** Hook 执行期间是否真实修改了暂存区 Index（基于提交前与失败后的 indexVersion 推进判定） */
  modifiedIndex: boolean;
}

/** Git Hook 阶段诊断提取入参 */
export interface ExtractHookStageDiagnosticParams {
  error: CommandError | null;
  stderr: string | null;
  hookLogs: readonly string[];
  /** 发起本次失败提交时的基准 expectedIndexVersion */
  submittedIndexVersion?: number | null;
  /** 失败后从错误载荷或写后重扫快照观测到的最新 indexVersion */
  latestIndexVersion?: number | null;
}

/** 正文收起态展示摘要 */
export interface ComposerBodyCollapsedSummary {
  hasContent: boolean;
  lineCount: number;
  summaryText: string;
}

const HOOK_STAGE_LABELS: Readonly<Record<string, string>> = {
  'prepare-commit-msg': 'prepare-commit-msg 钩子',
  'pre-commit': 'pre-commit 钩子',
  'commit-msg': 'commit-msg 钩子',
  'post-commit': 'post-commit 钩子',
  'pre-push': 'pre-push 钩子',
};

/** 后端 trace2 校验产出的权威 Hook 失败消息前缀（例如 "Git commit-msg hook failed: ..."） */
const TRACE2_HOOK_MESSAGE_PREFIX =
  /^\s*Git\s+(prepare-commit-msg|pre-commit|commit-msg|post-commit|pre-push)\s+hook\s+failed\b/i;

/** 词边界隔离的已知 Hook 阶段匹配（长名称在前，防止 prepare-commit-msg 内部误匹配 commit-msg） */
const HOOK_STAGE_TOKEN_PATTERN =
  /(?:^|[^A-Za-z0-9_-])(prepare-commit-msg|pre-commit|commit-msg|post-commit|pre-push)(?=$|[^A-Za-z0-9_-])/gi;

function isFiniteVersion(value: unknown): value is number {
  return typeof value === 'number' && Number.isFinite(value);
}

/** 在文本中按最后出现位置提取标准 Hook 阶段，避免前序已通过 Hook 的输出覆盖最终失败阶段 */
function findLastKnownHookStage(text: string): string | null {
  if (text.trim().length === 0) {
    return null;
  }
  const matcher = new RegExp(HOOK_STAGE_TOKEN_PATTERN.source, 'gi');
  let lastStage: string | null = null;
  let match = matcher.exec(text);
  while (match !== null) {
    const candidate = match[1]?.toLowerCase() ?? '';
    if (candidate in HOOK_STAGE_LABELS) {
      lastStage = candidate;
    }
    match = matcher.exec(text);
  }
  return lastStage;
}

/** 结合提交前基准与失败后观测到的真实 indexVersion 判断 Hook 是否修改了暂存区 */
function resolveHookModifiedIndex(
  error: CommandError,
  submittedIndexVersion: number | null | undefined,
  latestIndexVersion: number | null | undefined,
): boolean {
  if (!isFiniteVersion(submittedIndexVersion)) {
    return false;
  }
  const candidates: number[] = [];
  if (isFiniteVersion(latestIndexVersion)) {
    candidates.push(latestIndexVersion);
  }
  if (isFiniteVersion(error.latestIndexVersion)) {
    candidates.push(error.latestIndexVersion);
  }
  if (candidates.length === 0) {
    return false;
  }
  return Math.max(...candidates) > submittedIndexVersion;
}

/** 判断 stderr 有效行是否均已按序合并进 hookLogs，避免重复拼接干扰时间顺序 */
function areStderrLinesContainedInHookLogs(
  stderr: string,
  hookLogs: readonly string[],
): boolean {
  if (hookLogs.length === 0) {
    return false;
  }
  const stderrLines = stderr
    .split(/\r\n|\n|\r/)
    .map((line) => line.trim())
    .filter((line) => line.length > 0);
  if (stderrLines.length === 0) {
    return true;
  }
  const logSet = new Set(hookLogs.map((line) => line.trim()));
  return stderrLines.every((line) => logSet.has(line));
}

/**
 * 保护原生 <input>/<textarea> 撤销栈（Cmd+Z / Ctrl+Z）的受控值同步函数：
 * 仅当 DOM 当前 value 与目标外部状态不一致时才执行程序化写入；
 * 用户手工输入、快照刷新、提交失败或状态轮询期间值未偏离时绝不覆写 DOM value。
 */
export function syncTextInputDomValue(
  element: TextInputValueTarget | null,
  nextValue: string,
): boolean {
  if (element === null) {
    return false;
  }
  if (element.value === nextValue) {
    return false;
  }
  element.value = nextValue;
  return true;
}

/** 计算详细说明（Body）收起时的紧凑行数与状态提示 */
export function summarizeCollapsedBody(body: string): ComposerBodyCollapsedSummary {
  if (body.length === 0) {
    return {
      hasContent: false,
      lineCount: 0,
      summaryText: '详细说明已收起（可选填写）',
    };
  }
  const normalized = body.replace(/\r\n/g, '\n').replace(/\r/g, '\n');
  const lineCount = normalized.split('\n').length;
  return {
    hasContent: true,
    lineCount,
    summaryText: `已填写 ${lineCount} 行详细说明（已收起，提交时完整保留）`,
  };
}

/**
 * 按权威度分层提取 Git Hook 拒绝阶段，并基于真实 indexVersion 推进判定暂存区是否被 Hook 修改：
 * 1) 严格门控 error.code === 'HookFailed'，非 Hook 错误（如 GitCliFailed/ExternalLock）一律返回 null；
 * 2) 优先解析结构化 error.details 中的权威阶段字段；
 * 3) 其次解析后端 trace2 权威错误消息前缀；
 * 4) 最后按最后出现位置（last match index）扫描 stderr / hookLogs / error.message 兜底，避免前序通过钩子日志覆盖最终失败阶段。
 */
export function extractHookStageDiagnostic(
  params: ExtractHookStageDiagnosticParams,
): HookStageDiagnosticInfo | null {
  const { error, stderr, hookLogs, submittedIndexVersion, latestIndexVersion } = params;
  if (error === null || error.code !== 'HookFailed') {
    return null;
  }

  const modifiedIndex = resolveHookModifiedIndex(
    error,
    submittedIndexVersion,
    latestIndexVersion,
  );

  // 权威层 1：结构化 error.details 显式声明的 Hook 阶段字段
  if (error.details !== null && typeof error.details === 'object') {
    const detailsRecord = error.details as Record<string, unknown>;
    for (const key of ['hookStage', 'hookName', 'hook', 'stage'] as const) {
      const val = detailsRecord[key];
      if (typeof val === 'string' && val.trim().length > 0) {
        const matched = findLastKnownHookStage(val.trim());
        if (matched !== null) {
          return {
            stage: matched,
            label: HOOK_STAGE_LABELS[matched],
            modifiedIndex,
          };
        }
      }
    }
  }

  // 权威层 2：后端 trace2 精确归因的错误消息前缀（"Git <hook> hook failed"）
  const trace2Match = TRACE2_HOOK_MESSAGE_PREFIX.exec(error.message);
  if (trace2Match !== null) {
    const stage = trace2Match[1].toLowerCase();
    if (stage in HOOK_STAGE_LABELS) {
      return {
        stage,
        label: HOOK_STAGE_LABELS[stage],
        modifiedIndex,
      };
    }
  }

  // 权威层 3：按时间顺序以最后出现位置扫描 hookLogs / stderr，最后回退 error.message
  const hasStderr = stderr !== null && stderr.trim().length > 0;
  const nonEmptyLogs = hookLogs.filter((line) => line.trim().length > 0);
  let fallbackLogText = '';
  if (hasStderr && nonEmptyLogs.length > 0) {
    fallbackLogText = areStderrLinesContainedInHookLogs(stderr, nonEmptyLogs)
      ? nonEmptyLogs.join('\n')
      : [...nonEmptyLogs, stderr].join('\n');
  } else if (hasStderr) {
    fallbackLogText = stderr;
  } else if (nonEmptyLogs.length > 0) {
    fallbackLogText = nonEmptyLogs.join('\n');
  }

  const fromLogs = findLastKnownHookStage(fallbackLogText);
  if (fromLogs !== null) {
    return {
      stage: fromLogs,
      label: HOOK_STAGE_LABELS[fromLogs],
      modifiedIndex,
    };
  }

  const fromMessage = findLastKnownHookStage(error.message);
  if (fromMessage !== null) {
    return {
      stage: fromMessage,
      label: HOOK_STAGE_LABELS[fromMessage],
      modifiedIndex,
    };
  }

  return {
    stage: 'git-hook',
    label: 'Git Hook 校验',
    modifiedIndex,
  };
}

/** 根据文件列表统计本次将提交的已暂存文件数，供 Composer 展示清晰提交范围 */
export function countCommitIncludedStagedFiles(
  files: readonly {
    indexStatus: string;
    worktreeStatus: string;
    isConflicted: boolean;
  }[],
): number {
  let count = 0;
  for (const entry of files) {
    const conflicted =
      entry.isConflicted ||
      entry.indexStatus === 'Conflicted' ||
      entry.worktreeStatus === 'Conflicted';
    if (
      !conflicted &&
      entry.indexStatus !== 'Unmodified' &&
      entry.indexStatus !== 'Untracked'
    ) {
      count += 1;
    }
  }
  return count;
}
