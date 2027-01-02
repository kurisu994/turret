// 主壳 Wave 4B Tags 远端操作组合入口（委托 tag-push-operation 与 tag-delete-remote-operation）
import type { RepoSnapshot } from '$lib/ipc';
import { createTagDeleteRemoteOperation } from './tag-delete-remote-operation';
import type { TagOperationsDeps } from './tag-operation-types';
import { createTagPushOperation } from './tag-push-operation';

/** 创建标签远端同步（单/全量推送与两阶段远端删除）组合执行器 */
export function createTagRemoteOperations(
  deps: TagOperationsDeps,
  resolveWriteContext: (explicitRepoId?: string) => {
    readonly snapshot: RepoSnapshot;
    readonly capturedGen: number;
    readonly initiatedLockSeq: number;
  },
) {
  const { pushTags } = createTagPushOperation(deps, resolveWriteContext);
  const { prepareDeleteTagRemote, deleteTagRemote } =
    createTagDeleteRemoteOperation(deps, resolveWriteContext);

  return {
    pushTags,
    prepareDeleteTagRemote,
    deleteTagRemote,
  };
}
