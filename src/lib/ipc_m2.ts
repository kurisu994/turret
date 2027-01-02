// Milestone 2（Wave 1A）跨边界 IPC 类型契约、运行时守卫与类型安全调用辅助

// 仅在函数体内引用 IPC_COMMANDS 与 invokeCommand，避免与 ./ipc 形成顶层值初始化环
import { IPC_COMMANDS, invokeCommand } from './ipc';
import type {
  ExecuteUndoRequest,
  ExecuteUndoResponse,
  UndoPreviewRequest,
  UndoPreviewResponse,
  UndoStateRequest,
  UndoStateResponse,
} from './ipc/m2-undo';
import {
  validateExecuteUndoRequest,
  validateUndoPreviewRequest,
  validateUndoStateRequest,
} from './ipc/m2-undo';
import { assertM11Validation } from './ipc/validation';

export type {
  ExecuteUndoRequest,
  ExecuteUndoResponse,
  UndoActionKind,
  UndoEntrySummary,
  UndoExternalChangeItem,
  UndoExternalChangeKind,
  UndoPreviewRequest,
  UndoPreviewResponse,
  UndoPreviewScopeItem,
  UndoScopeItemKind,
  UndoStateRequest,
  UndoStateResponse,
} from './ipc/m2-undo';
export {
  UNDO_ACTION_KINDS,
  UNDO_EXTERNAL_CHANGE_KINDS,
  UNDO_REVALIDATION_TOKEN_PREFIX,
  UNDO_SCOPE_ITEM_KINDS,
  isUndoActionKind,
  isUndoExternalChangeKind,
  isUndoScopeItemKind,
  validateExecuteUndoRequest,
  validateUndoPreviewRequest,
  validateUndoRevalidationTokenField,
  validateUndoStateRequest,
} from './ipc/m2-undo';

function freezeRequest<T extends object>(snapshot: T): Readonly<T> {
  return Object.freeze(snapshot);
}

/** 只读查询指定仓库当前的进程内存撤销栈状态摘要（20A.2） */
export async function repoGetUndoState(
  request: UndoStateRequest,
): Promise<UndoStateResponse> {
  assertM11Validation(
    validateUndoStateRequest(request),
    IPC_COMMANDS.REPO_GET_UNDO_STATE,
  );
  const frozen = freezeRequest<UndoStateRequest>({
    repoId: request.repoId,
  });
  return await invokeCommand(IPC_COMMANDS.REPO_GET_UNDO_STATE, {
    request: frozen,
  });
}

/** 只读预览仓库栈顶撤销操作、检出外部二次修改并获取重验令牌（20A.2，绝不消耗备份） */
export async function repoPreviewUndo(
  request: UndoPreviewRequest,
): Promise<UndoPreviewResponse> {
  assertM11Validation(
    validateUndoPreviewRequest(request),
    IPC_COMMANDS.REPO_PREVIEW_UNDO,
  );
  const snapshot: UndoPreviewRequest = {
    repoId: request.repoId,
  };
  if (request.expectedEntryId !== undefined) {
    snapshot.expectedEntryId = request.expectedEntryId;
  }
  const frozen = freezeRequest(snapshot);
  return await invokeCommand(IPC_COMMANDS.REPO_PREVIEW_UNDO, {
    request: frozen,
  });
}

/** 在单仓串行写队列内重新核验实时状态与重验令牌并执行本地撤销恢复（20B.1，绝不触碰远端） */
export async function repoExecuteUndo(
  request: ExecuteUndoRequest,
): Promise<ExecuteUndoResponse> {
  assertM11Validation(
    validateExecuteUndoRequest(request),
    IPC_COMMANDS.REPO_EXECUTE_UNDO,
  );
  const snapshot: ExecuteUndoRequest = {
    repoId: request.repoId,
    entryId: request.entryId,
    revalidationToken: request.revalidationToken,
    allowOverwriteExternalChanges: request.allowOverwriteExternalChanges ?? false,
    operationId: request.operationId,
    expectedStateVersion: request.expectedStateVersion,
  };
  if (request.expectedIndexVersion !== undefined) {
    snapshot.expectedIndexVersion = request.expectedIndexVersion;
  }
  const frozen = freezeRequest(snapshot);
  return await invokeCommand(IPC_COMMANDS.REPO_EXECUTE_UNDO, {
    request: frozen,
  });
}
