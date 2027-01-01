// Stash 视图与异步竞态控制器公共类型契约（12B.4）
import type {
  CommandError,
  StashDetailRequest,
  StashDetailResponse,
  StashEntry,
  StashFileSource,
  StashListRequest,
  StashListResponse,
} from '$lib/ipc';
import type {
  ApplyOrPopStashInput,
  DropStashInput,
  StashMutationExecutionResult,
} from '../../app/stash-operations';

/** Stash 列表只读查询执行器签名 */
export type StashListFetcher = (
  request: StashListRequest,
) => Promise<StashListResponse>;

/** Stash 详情与单文件 Diff 预览只读查询执行器签名 */
export type StashDetailFetcher = (
  request: StashDetailRequest,
) => Promise<StashDetailResponse>;

/** Stash 列表与详情异步控制器只读状态快照 */
export interface StashViewState {
  readonly repoId: string | null;
  readonly selectionGeneration: number;
  readonly sessionToken: number;
  readonly entries: readonly StashEntry[];
  readonly stateVersion: number | null;
  readonly loadingList: boolean;
  readonly listError: CommandError | null;
  readonly selectedStashOid: string | null;
  readonly detail: StashDetailResponse | null;
  readonly loadingDetail: boolean;
  readonly detailError: CommandError | null;
  readonly selectedPreviewPath: string | null;
  readonly selectedPreviewSource: StashFileSource | null;
  readonly activeListRequestId: string | null;
  readonly activeDetailRequestId: string | null;
  readonly droppedStaleListCount: number;
  readonly droppedStaleDetailCount: number;
}

/** 创建 Stash 视图控制器的可选配置 */
export interface StashViewControllerOptions {
  readonly listFetcher?: StashListFetcher;
  readonly detailFetcher?: StashDetailFetcher;
  readonly onChange?: (state: StashViewState) => void;
}

/** Stash 视图异步竞态控制器接口 */
export interface StashViewController {
  getState(): StashViewState;
  subscribe(listener: (state: StashViewState) => void): () => void;
  setContext(
    repoId: string | null,
    selectionGeneration?: number,
    options?: { autoLoad?: boolean },
  ): Promise<StashListResponse | null>;
  refreshList(): Promise<StashListResponse | null>;
  selectStash(
    stashOid: string | null,
    options?: {
      previewPath?: string | null;
      previewSource?: StashFileSource | null;
    },
  ): Promise<StashDetailResponse | null>;
  selectPreviewFile(
    repoPath: string | null,
    source?: StashFileSource | null,
  ): Promise<StashDetailResponse | null>;
  switchPreviewSource(
    source: 'Worktree' | 'IndexOnly',
  ): Promise<StashDetailResponse | null>;
  clear(): void;
  dispose(): void;
}

/** Stash 详情组件写操作回调集合 */
export interface StashDetailActionHandlers {
  readonly onApplyStash?: (
    input: ApplyOrPopStashInput,
  ) => Promise<StashMutationExecutionResult | void>;
  readonly onPopStash?: (
    input: ApplyOrPopStashInput,
  ) => Promise<StashMutationExecutionResult | void>;
  readonly onDropStash?: (
    input: DropStashInput,
  ) => Promise<StashMutationExecutionResult | void>;
  readonly onOpenWorkingCopy?: () => void;
}
