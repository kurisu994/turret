// M1.2（Wave 2A）跨边界 IPC 类型契约、运行时守卫与类型安全调用辅助

// 仅在函数体内引用 IPC_COMMANDS 与 invokeCommand，避免与 ./ipc 形成顶层值初始化环
import { IPC_COMMANDS, invokeCommand } from './ipc';
import type { RepoSnapshot } from './ipc/models';
import type {
  AppendGitignoreRequest,
  AppendGitignoreResponse,
  ApplyHunkRequest,
  DiscardFilesRequest,
  DiscardFilesResponse,
  PrepareDiscardFilesRequest,
  PrepareDiscardFilesResponse,
} from './ipc/m12-workspace';
import {
  validateAppendGitignoreRequest,
  validateApplyHunkRequest,
  validateDiscardFilesRequest,
  validatePrepareDiscardFilesRequest,
} from './ipc/m12-workspace';
import { assertM11Validation } from './ipc/validation';

export type {
  AppendGitignoreRequest,
  AppendGitignoreResponse,
  ApplyHunkRequest,
  DiscardExpectedTarget,
  DiscardFileOutcomeKind,
  DiscardFileResult,
  DiscardFilesRequest,
  DiscardFilesResponse,
  DiscardPendingItem,
  DiscardTargetKind,
  HunkAction,
  IgnoreRuleMode,
  M12ValidationOptions,
  PathValidationPlatform,
  PrepareDiscardFilesRequest,
  PrepareDiscardFilesResponse,
} from './ipc/m12-workspace';
export {
  DISCARD_FILE_OUTCOME_KINDS,
  DISCARD_TARGET_KINDS,
  HUNK_ACTIONS,
  IGNORE_RULE_MODES,
  detectHostPathPlatform,
  isDiscardFileOutcomeKind,
  isDiscardTargetKind,
  isHunkAction,
  isIgnoreRuleMode,
  validateAppendGitignoreRequest,
  validateApplyHunkRequest,
  validateDiscardFilesRequest,
  validatePrepareDiscardFilesRequest,
} from './ipc/m12-workspace';

/** 对指定文件的单个 Hunk 执行 Stage / Unstage / Discard 局部写入 */
export async function repoApplyHunk(
  request: ApplyHunkRequest,
): Promise<RepoSnapshot> {
  assertM11Validation(
    validateApplyHunkRequest(request),
    IPC_COMMANDS.REPO_APPLY_HUNK,
  );
  return await invokeCommand(IPC_COMMANDS.REPO_APPLY_HUNK, { request });
}

/** 只读按需计算指定路径的 Discard 确认锚点与绑定版本号，供前端确认弹框展示并原样回传给 `repoDiscardFiles` */
export async function repoPrepareDiscardFiles(
  request: PrepareDiscardFilesRequest,
): Promise<PrepareDiscardFilesResponse> {
  assertM11Validation(
    validatePrepareDiscardFilesRequest(request),
    IPC_COMMANDS.REPO_PREPARE_DISCARD_FILES,
  );
  return await invokeCommand(IPC_COMMANDS.REPO_PREPARE_DISCARD_FILES, {
    request,
  });
}

/** 安全丢弃工作区文件改动（已跟踪文件恢复为 Index，未跟踪文件移入系统废纸篓） */
export async function repoDiscardFiles(
  request: DiscardFilesRequest,
): Promise<DiscardFilesResponse> {
  assertM11Validation(
    validateDiscardFilesRequest(request),
    IPC_COMMANDS.REPO_DISCARD_FILES,
  );
  return await invokeCommand(IPC_COMMANDS.REPO_DISCARD_FILES, { request });
}

/** 向仓库根 `.gitignore` 安全追加精确路径、扩展名或目录忽略规则 */
export async function repoAppendGitignore(
  request: AppendGitignoreRequest,
): Promise<AppendGitignoreResponse> {
  assertM11Validation(
    validateAppendGitignoreRequest(request),
    IPC_COMMANDS.REPO_APPEND_GITIGNORE,
  );
  return await invokeCommand(IPC_COMMANDS.REPO_APPEND_GITIGNORE, { request });
}
