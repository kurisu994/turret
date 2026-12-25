import {
  IPC_COMMANDS,
  invokeCommand,
  windowFocusOrOpenRepo,
  type CommandError,
  type RepoSnapshot,
  type WindowFocusRequest,
  type WindowFocusResponse,
} from '$lib/ipc';

/** 通过冻结 IPC 调用后端打开本地仓库（兼容 M1.0 单测与历史测试桩） */
export function invokeOpenRepo(path: string): Promise<RepoSnapshot> {
  return invokeCommand(IPC_COMMANDS.REPO_OPEN, { path });
}

/** 通过冻结 M1.1 IPC 执行带窗口归属判定的聚焦/开窗命令（5.3 节防跨窗错配权威路径） */
export function invokeFocusOrOpenRepo(
  request: WindowFocusRequest,
): Promise<WindowFocusResponse> {
  return windowFocusOrOpenRepo(request);
}

/**
 * 判定 `window_focus_or_open_repo` 异常是否仅来自未实现该命令的 M1.0 历史测试桩：
 * 真实后端的业务错误（InvalidInput / NotGitRepo / IoError / RepoLocked 等）一律不降级，直接上抛。
 */
export function isWindowFocusFallbackError(error: CommandError): boolean {
  if (error.code === 'NotImplemented') {
    return true;
  }
  return (
    error.code === 'Internal' &&
    error.message.includes('Unexpected IPC command') &&
    error.message.includes(IPC_COMMANDS.WINDOW_FOCUS_OR_OPEN_REPO)
  );
}

/**
 * 判断普通打开返回的 `WindowFocusResponse` 是否应更新当前窗口的仓库快照（5.3 节防跨窗状态错配）：
 * 仅当结果非 `ReservedConcurrent`、归属窗口标签与当前窗口精确一致且携带非空快照时允许消费；
 * 若已归属其他窗口（`FocusedExisting` / `OpenedNew` 于他窗）或并发占位（`ReservedConcurrent`），绝不切换当前窗口状态。
 */
export function shouldConsumeWindowFocusSnapshot(
  response: WindowFocusResponse,
  currentWindowLabel: string | null,
): boolean {
  if (response.outcome === 'ReservedConcurrent' || response.snapshot === null) {
    return false;
  }
  const normalizedCurrent =
    typeof currentWindowLabel === 'string' && currentWindowLabel.trim().length > 0
      ? currentWindowLabel.trim()
      : 'main';
  return response.windowLabel.trim() === normalizedCurrent;
}

/** 通过冻结 IPC 调用后端重新读取指定仓库最新快照 */
export function invokeRefreshRepoSnapshot(repoId: string): Promise<RepoSnapshot> {
  return invokeCommand(IPC_COMMANDS.REPO_GET_SNAPSHOT, { repoId });
}
