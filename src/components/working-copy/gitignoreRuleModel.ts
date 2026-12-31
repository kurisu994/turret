// 工作副本 .gitignore 规则生成、特殊字符转义、平台归一化与已追踪保护纯逻辑
// 严格对齐 src-tauri/src/git/cli_writer/gitignore.rs 与 src/lib/ipc/m12-workspace.ts
import {
  detectHostPathPlatform,
  validateAppendGitignoreRequest,
  type AppendGitignoreRequest,
  type FileStatusEntry,
  type IgnoreRuleMode,
  type PathValidationPlatform,
} from '$lib/ipc';

/** 已追踪文件执行 Ignore 时的统一中文保护说明（绝不擅自 untrack） */
export const TRACKED_FILE_IGNORE_NOTICE =
  '该文件当前已被 Git 追踪，追加 .gitignore 规则不会自动取消追踪；如需忽略，请先手动移除追踪（例如执行 git rm --cached）后再添加忽略规则。';

/** 无法可靠判定目录类型时的保守中文说明 */
export const UNKNOWN_TARGET_KIND_IGNORE_NOTICE =
  '当前无法可靠确认目标是普通文件还是目录，为避免与后端类型校验失配或误扩大忽略范围，已禁用自动生成 .gitignore 规则。';

/** 忽略规则目标类型（可信文件 / 可信目录 / 未知需保守禁用） */
export type IgnoreTargetKind = 'file' | 'directory' | 'unknown';

const UTF8_DECODER_FATAL = new TextDecoder('utf-8', {
  fatal: true,
  ignoreBOM: true,
});
const UTF8_ENCODER = new TextEncoder();

/** 解码 repoPath（含 gitraw: / gitraw:lit: 编码）为 UTF-8 相对路径 */
export function decodeRepoPathToUtf8(
  rawRepoPath: string,
): { readonly ok: true; readonly path: string } | { readonly ok: false; readonly error: string } {
  if (typeof rawRepoPath !== 'string' || rawRepoPath.length === 0) {
    return { ok: false, error: '目标路径不能为空。' };
  }
  if (rawRepoPath.includes('\0')) {
    return { ok: false, error: '目标路径不得包含 NUL 字节。' };
  }

  if (rawRepoPath.startsWith('gitraw:lit:')) {
    const literal = rawRepoPath.slice('gitraw:lit:'.length);
    if (literal.length === 0) {
      return { ok: false, error: 'gitraw:lit: 路径编码不能为空。' };
    }
    return { ok: true, path: literal };
  }

  if (rawRepoPath.startsWith('gitraw:')) {
    const hex = rawRepoPath.slice('gitraw:'.length);
    if (hex.length === 0 || hex.length % 2 !== 0 || !/^[0-9a-fA-F]+$/.test(hex)) {
      return { ok: false, error: 'gitraw: 十六进制路径编码格式非法。' };
    }
    const bytes = new Uint8Array(hex.length / 2);
    for (let i = 0; i < bytes.length; i += 1) {
      bytes[i] = Number.parseInt(hex.slice(i * 2, i * 2 + 2), 16);
    }
    for (let i = 0; i < bytes.length; i += 1) {
      if (bytes[i] === 0x00) {
        return { ok: false, error: '解码后的路径不得包含 NUL 字节。' };
      }
    }
    try {
      return { ok: true, path: UTF8_DECODER_FATAL.decode(bytes) };
    } catch {
      return {
        ok: false,
        error: '非 UTF-8 原始字节路径暂不支持自动生成 .gitignore 文本规则。',
      };
    }
  }

  return { ok: true, path: rawRepoPath };
}

/**
 * 按 `.gitignore` 语义转义路径或模式文本中的特殊字符，与 Rust `gitignore.rs::escape_gitignore_literal` 100% 对齐：
 * - 转义 `\`、`*`、`?`、`[`、`]`；
 * - 未以 `/` 根锚定时，转义行首 `#` 与 `!`；
 * - 逐个转义尾随空格为 `\ ` 防止被 Git 自动裁剪。
 */
export function escapeGitignoreLiteral(
  raw: string,
  anchoredAtRoot: boolean,
): string {
  let trailingSpaces = 0;
  for (let i = raw.length - 1; i >= 0; i -= 1) {
    if (raw.charCodeAt(i) === 0x20) {
      trailingSpaces += 1;
    } else {
      break;
    }
  }

  const core = raw.slice(0, raw.length - trailingSpaces);
  let out = '';
  let charIndex = 0;
  for (const ch of core) {
    const needsEscape =
      ch === '\\' ||
      ch === '*' ||
      ch === '?' ||
      ch === '[' ||
      ch === ']' ||
      (!anchoredAtRoot && charIndex === 0 && (ch === '#' || ch === '!'));
    if (needsEscape) {
      out += '\\';
    }
    out += ch;
    charIndex += 1;
  }

  for (let i = 0; i < trailingSpaces; i += 1) {
    out += '\\ ';
  }
  return out;
}

/** 单条 `.gitignore` 规则生成结果 */
export type BuildGitignoreRuleResult =
  | { readonly ok: true; readonly rule: string }
  | { readonly ok: false; readonly reason: string };

/**
 * 按目标平台与规则粒度生成规范化 `.gitignore` 匹配行，与 Rust `build_gitignore_rule_for_target` 100% 一致：
 * - Windows 将 `\` 归一为 `/` 后再转义通配符与尾随空格；
 * - POSIX（macOS / Linux）保留 `\` 作为文件名字符并转义为 `\\`；
 * - `Extension` 排除目录、无扩展名文件、纯点文件（如 `.gitignore`）及尾点文件名；
 * - `Directory` 排除位于仓库根目录的普通文件。
 */
export function buildGitignoreRuleForPlatform(
  rawRepoPath: string,
  mode: IgnoreRuleMode,
  isDirectory: boolean,
  pathPlatform: PathValidationPlatform = detectHostPathPlatform(),
): BuildGitignoreRuleResult {
  const decoded = decodeRepoPathToUtf8(rawRepoPath);
  if (!decoded.ok) {
    return { ok: false, reason: decoded.error };
  }
  const utf8Path = decoded.path;
  if (utf8Path.length === 0) {
    return { ok: false, reason: '目标路径不能为空。' };
  }
  if (utf8Path.includes('\n') || utf8Path.includes('\r')) {
    return {
      ok: false,
      reason: '包含换行符的路径无法安全写入 .gitignore 文本行规则。',
    };
  }

  let normalizedPath = utf8Path;
  if (pathPlatform === 'windows') {
    normalizedPath = utf8Path.replace(/\\/g, '/');
    if (
      normalizedPath.startsWith('/') ||
      normalizedPath.endsWith('/') ||
      normalizedPath.split('/').some((seg) => seg.length === 0)
    ) {
      return {
        ok: false,
        reason: `目标路径「${utf8Path}」包含非法路径分隔符或空段，无法生成 .gitignore 规则。`,
      };
    }
  } else if (
    normalizedPath.startsWith('/') ||
    normalizedPath.endsWith('/') ||
    normalizedPath.split('/').some((seg) => seg.length === 0)
  ) {
    return {
      ok: false,
      reason: `目标路径「${utf8Path}」包含非法路径分隔符或空段，无法生成 .gitignore 规则。`,
    };
  }

  // 拒绝 `.git` 与父目录穿越段（与 validateAppendGitignoreRequest 对齐）
  for (const segment of normalizedPath.split('/')) {
    if (segment === '.' || segment === '..') {
      return {
        ok: false,
        reason: '目标路径包含非法相对穿越段，无法生成 .gitignore 规则。',
      };
    }
    if (segment.toLowerCase() === '.git') {
      return {
        ok: false,
        reason: '禁止为 .git 管理目录生成 .gitignore 规则。',
      };
    }
  }

  if (mode === 'ExactPath') {
    const escaped = escapeGitignoreLiteral(normalizedPath, true);
    return {
      ok: true,
      rule: isDirectory ? `/${escaped}/` : `/${escaped}`,
    };
  }

  if (mode === 'Extension') {
    if (isDirectory) {
      return {
        ok: false,
        reason: '目录不支持按扩展名忽略，请改用精确路径或目录忽略规则。',
      };
    }
    const lastSlash = normalizedPath.lastIndexOf('/');
    const fileName =
      lastSlash >= 0 ? normalizedPath.slice(lastSlash + 1) : normalizedPath;
    const dotIdx = fileName.lastIndexOf('.');
    if (dotIdx <= 0 || dotIdx + 1 >= fileName.length) {
      return {
        ok: false,
        reason: `文件「${fileName}」没有有效扩展名，不支持按扩展名忽略。`,
      };
    }
    const ext = fileName.slice(dotIdx + 1);
    const escapedExt = escapeGitignoreLiteral(ext, true);
    return {
      ok: true,
      rule: `*.${escapedExt}`,
    };
  }

  // mode === 'Directory'
  let dirPath: string;
  if (isDirectory) {
    dirPath = normalizedPath;
  } else {
    const lastSlash = normalizedPath.lastIndexOf('/');
    if (lastSlash <= 0) {
      return {
        ok: false,
        reason: `文件「${normalizedPath}」位于仓库根目录，没有所属子目录可忽略。`,
      };
    }
    dirPath = normalizedPath.slice(0, lastSlash);
  }
  if (dirPath.length === 0) {
    return {
      ok: false,
      reason: '无法忽略整个仓库根目录，请改用精确路径或扩展名规则。',
    };
  }
  const escapedDir = escapeGitignoreLiteral(dirPath, true);
  return {
    ok: true,
    rule: `/${escapedDir}/`,
  };
}

/** 将无损解码后的 UTF-8 路径按原编码形式重编码（保留 gitraw: / gitraw:lit: 语义与首部 UTF-8 BOM） */
function reencodeRepoPathPreservingStyle(
  originalRepoPath: string,
  utf8Path: string,
): string {
  if (originalRepoPath.startsWith('gitraw:lit:')) {
    return `gitraw:lit:${utf8Path}`;
  }
  if (originalRepoPath.startsWith('gitraw:')) {
    const bytes = UTF8_ENCODER.encode(utf8Path);
    let hex = '';
    for (let i = 0; i < bytes.length; i += 1) {
      hex += bytes[i].toString(16).padStart(2, '0');
    }
    return `gitraw:${hex}`;
  }
  return utf8Path;
}

/**
 * 判定文件条目在工作区侧是否为未跟踪状态（涵盖普通 `??` 的 `Untracked / Untracked`、
 * `git rm --cached` 后保留工作区文件的 `Deleted / Untracked` 以及历史测试夹具 `Unmodified / Untracked`）
 */
export function isWorktreeUntrackedEntry(entry: FileStatusEntry): boolean {
  return !entry.isConflicted && entry.worktreeStatus === 'Untracked';
}

/**
 * 判定文件条目是否为“暂存区已标记移除追踪（Deleted），同时工作区保留未跟踪副本（Untracked）”混合态
 * （典型来源：执行 `git rm --cached <file>` 后工作区文件仍存在）
 */
export function isIndexDeletedWithUntrackedWorktree(
  entry: FileStatusEntry,
): boolean {
  return (
    !entry.isConflicted &&
    entry.indexStatus === 'Deleted' &&
    entry.worktreeStatus === 'Untracked'
  );
}

/**
 * 判定文件条目当前是否仍在 Git Index 中被追踪：
 * - 冲突条目、或工作区非未跟踪的变更条目，均属于 Index 已追踪（或未解除追踪）；
 * - Rust `status.rs` 对普通 `??` 返回 `Untracked / Untracked`，对 `git rm --cached` 后保留工作区文件返回 `Deleted / Untracked`；
 * - 上述两种状态及历史兼容夹具 `Unmodified / Untracked` 在当前 Index 中均不存在追踪条目，允许追加 `.gitignore` 规则。
 */
export function isTrackedFileEntry(entry: FileStatusEntry): boolean {
  if (entry.isConflicted) {
    return true;
  }
  if (
    entry.worktreeStatus === 'Untracked' &&
    (entry.indexStatus === 'Untracked' ||
      entry.indexStatus === 'Unmodified' ||
      entry.indexStatus === 'Deleted')
  ) {
    return false;
  }
  return true;
}

/** 基于可信来源解析忽略目标的文件/目录类型（无法可靠判定时返回 unknown 以保守禁用） */
export function resolveIgnoreTargetInfo(
  entry: FileStatusEntry,
  options?: {
    readonly isDirectory?: boolean | null;
    readonly targetKind?: IgnoreTargetKind;
    readonly siblingEntries?: readonly FileStatusEntry[];
    readonly pathPlatform?: PathValidationPlatform;
  },
): {
  readonly kind: IgnoreTargetKind;
  readonly effectiveRepoPath: string;
  readonly reason: string | null;
} {
  const pathPlatform = options?.pathPlatform ?? detectHostPathPlatform();
  const decoded = decodeRepoPathToUtf8(entry.repoPath);
  if (!decoded.ok) {
    return {
      kind: 'file',
      effectiveRepoPath: entry.repoPath,
      reason: null,
    };
  }

  const rawPath = decoded.path;
  const hasTrailingSep =
    rawPath.endsWith('/') || (pathPlatform === 'windows' && rawPath.endsWith('\\'));

  // 1. 显式传入 unknown 或 null：保守禁用
  if (options?.targetKind === 'unknown' || options?.isDirectory === null) {
    return {
      kind: 'unknown',
      effectiveRepoPath: entry.repoPath,
      reason: UNKNOWN_TARGET_KIND_IGNORE_NOTICE,
    };
  }

  // 2. 路径以尾分隔符结尾（如 git status 对未跟踪内嵌仓库/目录条目的 `subrepo/` 输出）
  if (hasTrailingSep) {
    if (options?.targetKind === 'file' || options?.isDirectory === false) {
      return {
        kind: 'unknown',
        effectiveRepoPath: entry.repoPath,
        reason: UNKNOWN_TARGET_KIND_IGNORE_NOTICE,
      };
    }
    const stripped = rawPath.slice(0, -1);
    const stillHasTrailingSep =
      stripped.length === 0 ||
      stripped.endsWith('/') ||
      (pathPlatform === 'windows' && stripped.endsWith('\\'));
    if (stillHasTrailingSep) {
      return {
        kind: 'unknown',
        effectiveRepoPath: entry.repoPath,
        reason: UNKNOWN_TARGET_KIND_IGNORE_NOTICE,
      };
    }
    return {
      kind: 'directory',
      effectiveRepoPath: reencodeRepoPathPreservingStyle(entry.repoPath, stripped),
      reason: null,
    };
  }

  // 3. 显式指定的可信目标类型
  if (options?.targetKind === 'directory' || options?.isDirectory === true) {
    return {
      kind: 'directory',
      effectiveRepoPath: entry.repoPath,
      reason: null,
    };
  }
  if (options?.targetKind === 'file' || options?.isDirectory === false) {
    return {
      kind: 'file',
      effectiveRepoPath: entry.repoPath,
      reason: null,
    };
  }

  // 4. 交叉核对同仓列表：若该路径同时作为其他条目的祖先目录前缀出现，不能盲目视为普通文件
  if (options?.siblingEntries && options.siblingEntries.length > 0) {
    const normalizedSelf =
      pathPlatform === 'windows' ? rawPath.replace(/\\/g, '/') : rawPath;
    const prefix = `${normalizedSelf}/`;
    for (const sibling of options.siblingEntries) {
      if (sibling.repoPath === entry.repoPath) {
        continue;
      }
      const sibDecoded = decodeRepoPathToUtf8(sibling.repoPath);
      if (!sibDecoded.ok) {
        continue;
      }
      const normalizedSib =
        pathPlatform === 'windows'
          ? sibDecoded.path.replace(/\\/g, '/')
          : sibDecoded.path;
      if (normalizedSib.startsWith(prefix)) {
        return {
          kind: 'unknown',
          effectiveRepoPath: entry.repoPath,
          reason: UNKNOWN_TARGET_KIND_IGNORE_NOTICE,
        };
      }
    }
  }

  // 5. git status --porcelain=v1 -z -uall 展开后的常规叶子条目（文件或符号链接在后端均对应 is_directory=false）
  return {
    kind: 'file',
    effectiveRepoPath: entry.repoPath,
    reason: null,
  };
}

/** 单个 Ignore 粒度选项的可用性评估 */
export interface IgnoreRuleModeOption {
  readonly mode: IgnoreRuleMode;
  readonly label: string;
  readonly available: boolean;
  readonly expectedRule: string | null;
  readonly disabledReason: string | null;
}

/** 目标条目的三粒度 Ignore 完整评估结果 */
export interface IgnoreRuleEvaluation {
  readonly isTracked: boolean;
  readonly isDirectory: boolean;
  readonly targetKind: IgnoreTargetKind;
  readonly trackedNotice: string | null;
  readonly targetKindNotice: string | null;
  readonly options: Readonly<Record<IgnoreRuleMode, IgnoreRuleModeOption>>;
}

/** 评估目标文件的精确路径 / 同扩展名 / 所在目录三种 `.gitignore` 规则可用性与预期规则文本 */
export function evaluateIgnoreRuleOptions(
  entry: FileStatusEntry,
  options?: {
    readonly isDirectory?: boolean | null;
    readonly targetKind?: IgnoreTargetKind;
    readonly siblingEntries?: readonly FileStatusEntry[];
    readonly pathPlatform?: PathValidationPlatform;
  },
): IgnoreRuleEvaluation {
  const pathPlatform = options?.pathPlatform ?? detectHostPathPlatform();
  const targetInfo = resolveIgnoreTargetInfo(entry, {
    isDirectory: options?.isDirectory,
    targetKind: options?.targetKind,
    siblingEntries: options?.siblingEntries,
    pathPlatform,
  });
  const isDirectory = targetInfo.kind === 'directory';
  const isUnknownKind = targetInfo.kind === 'unknown';
  const isTracked = isTrackedFileEntry(entry);
  const trackedNotice = isTracked ? TRACKED_FILE_IGNORE_NOTICE : null;
  const targetKindNotice = isUnknownKind
    ? (targetInfo.reason ?? UNKNOWN_TARGET_KIND_IGNORE_NOTICE)
    : null;

  const exactRes: BuildGitignoreRuleResult = isUnknownKind
    ? { ok: false, reason: targetKindNotice! }
    : buildGitignoreRuleForPlatform(
        targetInfo.effectiveRepoPath,
        'ExactPath',
        isDirectory,
        pathPlatform,
      );
  const extRes: BuildGitignoreRuleResult = isUnknownKind
    ? { ok: false, reason: targetKindNotice! }
    : buildGitignoreRuleForPlatform(
        targetInfo.effectiveRepoPath,
        'Extension',
        isDirectory,
        pathPlatform,
      );
  const dirRes: BuildGitignoreRuleResult = isUnknownKind
    ? { ok: false, reason: targetKindNotice! }
    : buildGitignoreRuleForPlatform(
        targetInfo.effectiveRepoPath,
        'Directory',
        isDirectory,
        pathPlatform,
      );

  const buildOption = (
    mode: IgnoreRuleMode,
    label: string,
    res: BuildGitignoreRuleResult,
  ): IgnoreRuleModeOption => {
    if (!res.ok) {
      return {
        mode,
        label,
        available: false,
        expectedRule: null,
        disabledReason: res.reason,
      };
    }
    if (isTracked) {
      return {
        mode,
        label,
        available: false,
        expectedRule: res.rule,
        disabledReason:
          '该文件已被 Git 追踪，追加 .gitignore 不会自动取消追踪，请先移除追踪（如 git rm --cached）。',
      };
    }
    return {
      mode,
      label,
      available: true,
      expectedRule: res.rule,
      disabledReason: null,
    };
  };

  return {
    isTracked,
    isDirectory,
    targetKind: targetInfo.kind,
    trackedNotice,
    targetKindNotice,
    options: {
      ExactPath: buildOption('ExactPath', '忽略精确路径', exactRes),
      Extension: buildOption('Extension', '忽略同扩展名文件', extRes),
      Directory: buildOption('Directory', '忽略所在目录', dirRes),
    },
  };
}

/** 构造并校验 AppendGitignoreRequest 的结果 */
export type BuildAppendGitignoreRequestResult =
  | { readonly ok: true; readonly request: AppendGitignoreRequest }
  | {
      readonly ok: false;
      readonly reason:
        | 'tracked_file'
        | 'unknown_target_kind'
        | 'unsupported_mode'
        | 'invalid_request';
      readonly message: string;
    };

/** 为文件条目构造完整且与后端 100% 对齐的 AppendGitignoreRequest（已追踪文件与未知类型均严格保护拒绝） */
export function buildAppendGitignoreRequestForEntry(params: {
  readonly repoId: string;
  readonly entry: FileStatusEntry;
  readonly mode: IgnoreRuleMode;
  readonly operationId: string;
  readonly expectedStateVersion: number;
  readonly expectedIndexVersion: number;
  readonly isDirectory?: boolean | null;
  readonly targetKind?: IgnoreTargetKind;
  readonly siblingEntries?: readonly FileStatusEntry[];
  readonly pathPlatform?: PathValidationPlatform;
}): BuildAppendGitignoreRequestResult {
  const pathPlatform = params.pathPlatform ?? detectHostPathPlatform();

  if (isTrackedFileEntry(params.entry)) {
    return {
      ok: false,
      reason: 'tracked_file',
      message: TRACKED_FILE_IGNORE_NOTICE,
    };
  }

  const targetInfo = resolveIgnoreTargetInfo(params.entry, {
    isDirectory: params.isDirectory,
    targetKind: params.targetKind,
    siblingEntries: params.siblingEntries,
    pathPlatform,
  });
  if (targetInfo.kind === 'unknown') {
    return {
      ok: false,
      reason: 'unknown_target_kind',
      message: targetInfo.reason ?? UNKNOWN_TARGET_KIND_IGNORE_NOTICE,
    };
  }

  const isDirectory = targetInfo.kind === 'directory';
  const ruleRes = buildGitignoreRuleForPlatform(
    targetInfo.effectiveRepoPath,
    params.mode,
    isDirectory,
    pathPlatform,
  );
  if (!ruleRes.ok) {
    return {
      ok: false,
      reason: 'unsupported_mode',
      message: ruleRes.reason,
    };
  }

  const request: AppendGitignoreRequest = {
    repoId: params.repoId,
    repoPath: targetInfo.effectiveRepoPath,
    mode: params.mode,
    expectedIsDirectory: isDirectory,
    expectedRule: ruleRes.rule,
    operationId: params.operationId,
    expectedStateVersion: params.expectedStateVersion,
    expectedIndexVersion: params.expectedIndexVersion,
  };

  const validation = validateAppendGitignoreRequest(request, { pathPlatform });
  if (!validation.ok) {
    return {
      ok: false,
      reason: 'invalid_request',
      message: validation.errors.join('；'),
    };
  }

  return { ok: true, request };
}
