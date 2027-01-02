// 活动仓库 Remotes 与 Tags 只读按需加载控制器（12D.3 / 12E.2 / 12I）：
// - 按 repoId + selectionGeneration + 单调请求序号防并发竞态，切仓/关仓立即作废旧在途响应；
// - 保持 repoListTags 默认纯本地离线（verifySignatures: false），支持按需触发签名核验；
// - 写操作返回权威远端列表后可通过 acceptTransactionalRemotes 原子同步并推进序号，防迟到旧读覆盖新写。
import {
  getIpcTransportAdapter,
  isTauriRuntime,
  normalizeCommandError,
  repoListRemotes,
  repoListTags,
  type CommandError,
  type RemoteEntry,
  type TagEntry,
} from '$lib/ipc';
import { repoStore } from '$stores/repo.svelte';
import { redactCommandError } from '../components/toolbar/Activity.redact';

/** Remotes / Tags 只读加载结果状态 */
export type RemotesTagsLoadStatus =
  | 'accepted'
  | 'superseded'
  | 'stale_session'
  | 'unavailable'
  | 'failed';

/** 远端列表只读加载结果 */
export interface RemotesLoadResult {
  readonly status: RemotesTagsLoadStatus;
  readonly remotes: readonly RemoteEntry[] | null;
  readonly stateVersion: number | null;
  readonly error: CommandError | null;
}

/** 标签列表只读加载结果 */
export interface TagsLoadResult {
  readonly status: RemotesTagsLoadStatus;
  readonly tags: readonly TagEntry[] | null;
  readonly stateVersion: number | null;
  readonly error: CommandError | null;
}

/** Remotes & Tags 加载器显式依赖 */
export interface RemotesTagsLoaderDeps {
  readonly isSameActiveRepoSession: (
    repoId: string,
    capturedGen: number,
  ) => boolean;
  readonly setRemotesState: (next: {
    readonly repoId: string | null;
    readonly remotes: readonly RemoteEntry[] | null;
    readonly stateVersion: number | null;
    readonly loading: boolean;
    readonly error: string | null;
  }) => void;
  readonly getRemotesRepoId: () => string | null;
  readonly getRemotesStateVersion: () => number | null;
  readonly setTagsState: (next: {
    readonly repoId: string | null;
    readonly tags: readonly TagEntry[] | null;
    readonly stateVersion: number | null;
    readonly loading: boolean;
    readonly error: string | null;
  }) => void;
  readonly getTagsRepoId: () => string | null;
  readonly getTagsStateVersion: () => number | null;
  readonly getVerifyTagSignatures?: () => boolean;
  readonly sanitizeError?: (error: CommandError) => CommandError;
}

/** 比较两个字符串数组是否逐项相等 */
function areStringArraysEqual(
  left: readonly string[],
  right: readonly string[],
): boolean {
  if (left.length !== right.length) {
    return false;
  }
  for (let i = 0; i < left.length; i += 1) {
    if (left[i] !== right[i]) {
      return false;
    }
  }
  return true;
}

/** 比较两份远端 URL 条目列表的编辑与脱敏关键字段是否一致 */
function areRemoteUrlEntriesEqual(
  left: RemoteEntry['fetchUrlEntries'],
  right: RemoteEntry['fetchUrlEntries'],
): boolean {
  const a = left ?? [];
  const b = right ?? [];
  if (a.length !== b.length) {
    return false;
  }
  for (let i = 0; i < a.length; i += 1) {
    if (
      a[i].entryId !== b[i].entryId ||
      a[i].displayUrl !== b[i].displayUrl ||
      a[i].hasRedactedCredentials !== b[i].hasRedactedCredentials ||
      a[i].editable !== b[i].editable
    ) {
      return false;
    }
  }
  return true;
}

/**
 * 判定前后两份权威远端配置列表是否发生语义变化（W4B-R1-P1-03）：
 * - 由有效列表变为 `null`（例如旧版本响应被丢弃）或由 `null` 变为有效列表一律视为变化；
 * - 任一远端的名称、配置指纹、Fetch/Push 地址、继承标记或凭据脱敏标记变化均返回 `true`；
 * - 仅当两份列表配置完全一致时返回 `false`，避免无变化刷新误伤合法提交流程。
 */
export function haveRemotesAuthorityChanged(
  prev: readonly RemoteEntry[] | null,
  next: readonly RemoteEntry[] | null,
): boolean {
  if (prev === next) {
    return false;
  }
  if (prev === null || next === null) {
    return true;
  }
  if (prev.length !== next.length) {
    return true;
  }
  for (let i = 0; i < prev.length; i += 1) {
    const a = prev[i];
    const b = next[i];
    if (
      a.name !== b.name ||
      a.configFingerprint !== b.configFingerprint ||
      a.pushUrlInherited !== b.pushUrlInherited ||
      (a.hasRedactedCredentials === true) !== (b.hasRedactedCredentials === true) ||
      !areStringArraysEqual(a.fetchUrls, b.fetchUrls) ||
      !areStringArraysEqual(a.pushUrls, b.pushUrls) ||
      !areRemoteUrlEntriesEqual(a.fetchUrlEntries, b.fetchUrlEntries) ||
      !areRemoteUrlEntriesEqual(a.pushUrlEntries, b.pushUrlEntries)
    ) {
      return true;
    }
  }
  return false;
}

/** 判断后端错误是否属于未实现或测试桩未注册的静默降级错误（保证既有 11C/3B UI 测试平滑回退） */
function isGracefulFallbackLoadError(error: CommandError): boolean {
  if (error.code === 'NotImplemented') {
    return true;
  }
  const msg = error.message.toLowerCase();
  return (
    msg.includes('not mocked') ||
    msg.includes('unhandled command') ||
    msg.includes('unexpected command') ||
    msg.includes('unknown command') ||
    msg.includes('unsupported command') ||
    msg.includes('未注册')
  );
}

/** 创建活动仓库 Remotes 与 Tags 只读加载器 */
export function createRemotesTagsLoader(deps: RemotesTagsLoaderDeps) {
  const sanitize = deps.sanitizeError ?? redactCommandError;
  let remotesFetchSeq = 0;
  let tagsFetchSeq = 0;

  /** 检查当前宿主是否存在可用 IPC 通道 */
  function hasIpcTransport(): boolean {
    return isTauriRuntime() || getIpcTransportAdapter() !== null;
  }

  /** 按需拉取当前活动仓库的远端配置列表（repoListRemotes） */
  async function loadRemotesForActiveRepo(
    targetRepoId: string,
    expectedGen: number,
    options?: { readonly silentFallbackOnUnsupported?: boolean },
  ): Promise<RemotesLoadResult> {
    if (!deps.isSameActiveRepoSession(targetRepoId, expectedGen)) {
      return {
        status: 'stale_session',
        remotes: null,
        stateVersion: null,
        error: null,
      };
    }
    if (targetRepoId.trim().length === 0 || !hasIpcTransport()) {
      return {
        status: 'unavailable',
        remotes: null,
        stateVersion: null,
        error: null,
      };
    }

    const reqSeq = ++remotesFetchSeq;
    const isKeepingExisting = deps.getRemotesRepoId() === targetRepoId;
    if (!isKeepingExisting) {
      deps.setRemotesState({
        repoId: targetRepoId,
        remotes: null,
        stateVersion: null,
        loading: true,
        error: null,
      });
    } else {
      deps.setRemotesState({
        repoId: targetRepoId,
        remotes: null,
        stateVersion: deps.getRemotesStateVersion(),
        loading: true,
        error: null,
      });
    }

    try {
      const response = await repoListRemotes({ repoId: targetRepoId });
      if (!deps.isSameActiveRepoSession(targetRepoId, expectedGen)) {
        return {
          status: 'stale_session',
          remotes: null,
          stateVersion: null,
          error: null,
        };
      }
      if (reqSeq !== remotesFetchSeq) {
        return {
          status: 'superseded',
          remotes: null,
          stateVersion: null,
          error: null,
        };
      }
      if (response.repoId !== targetRepoId) {
        const mismatchErr: CommandError = {
          code: 'StaleState',
          message: '远端列表响应所属仓库与当前活跃仓库不匹配，已忽略。',
          retryable: true,
          details: { expectedRepoId: targetRepoId, actualRepoId: response.repoId },
        };
        deps.setRemotesState({
          repoId: targetRepoId,
          remotes: null,
          stateVersion: deps.getRemotesStateVersion(),
          loading: false,
          error: mismatchErr.message,
        });
        return {
          status: 'failed',
          remotes: null,
          stateVersion: null,
          error: mismatchErr,
        };
      }

      const currentVersion =
        deps.getRemotesRepoId() === targetRepoId
          ? (deps.getRemotesStateVersion() ?? 0)
          : 0;
      const minExpectedVersion = Math.max(
        currentVersion,
        repoStore.snapshot?.repoId === targetRepoId
          ? repoStore.snapshot.stateVersion
          : 0,
      );
      if (
        minExpectedVersion > 0 &&
        response.stateVersion > 0 &&
        response.stateVersion < minExpectedVersion
      ) {
        if (reqSeq === remotesFetchSeq) {
          deps.setRemotesState({
            repoId: targetRepoId,
            remotes: null,
            stateVersion: deps.getRemotesStateVersion(),
            loading: false,
            error: null,
          });
        }
        return {
          status: 'superseded',
          remotes: null,
          stateVersion: null,
          error: null,
        };
      }

      deps.setRemotesState({
        repoId: targetRepoId,
        remotes: response.remotes,
        stateVersion: response.stateVersion,
        loading: false,
        error: null,
      });
      return {
        status: 'accepted',
        remotes: response.remotes,
        stateVersion: response.stateVersion,
        error: null,
      };
    } catch (err) {
      if (!deps.isSameActiveRepoSession(targetRepoId, expectedGen)) {
        return {
          status: 'stale_session',
          remotes: null,
          stateVersion: null,
          error: null,
        };
      }
      if (reqSeq !== remotesFetchSeq) {
        return {
          status: 'superseded',
          remotes: null,
          stateVersion: null,
          error: null,
        };
      }
      const normalized = sanitize(normalizeCommandError(err));
      if (
        options?.silentFallbackOnUnsupported !== false &&
        isGracefulFallbackLoadError(normalized)
      ) {
        deps.setRemotesState({
          repoId: null,
          remotes: null,
          stateVersion: null,
          loading: false,
          error: null,
        });
        return {
          status: 'unavailable',
          remotes: null,
          stateVersion: null,
          error: null,
        };
      }
      deps.setRemotesState({
        repoId: targetRepoId,
        remotes: null,
        stateVersion: deps.getRemotesStateVersion(),
        loading: false,
        error: normalized.message,
      });
      return {
        status: 'failed',
        remotes: null,
        stateVersion: null,
        error: normalized,
      };
    }
  }

  /** 按需拉取当前活动仓库的标签元数据列表（repoListTags，纯本地离线） */
  async function loadTagsForActiveRepo(
    targetRepoId: string,
    expectedGen: number,
    options?: {
      readonly verifySignatures?: boolean;
      readonly silentFallbackOnUnsupported?: boolean;
    },
  ): Promise<TagsLoadResult> {
    if (!deps.isSameActiveRepoSession(targetRepoId, expectedGen)) {
      return {
        status: 'stale_session',
        tags: null,
        stateVersion: null,
        error: null,
      };
    }
    if (targetRepoId.trim().length === 0 || !hasIpcTransport()) {
      return {
        status: 'unavailable',
        tags: null,
        stateVersion: null,
        error: null,
      };
    }

    const reqSeq = ++tagsFetchSeq;
    const verifySignatures =
      options?.verifySignatures ?? deps.getVerifyTagSignatures?.() ?? false;
    deps.setTagsState({
      repoId: targetRepoId,
      tags: null,
      stateVersion:
        deps.getTagsRepoId() === targetRepoId ? deps.getTagsStateVersion() : null,
      loading: true,
      error: null,
    });

    try {
      const response = await repoListTags({
        repoId: targetRepoId,
        verifySignatures,
      });
      if (!deps.isSameActiveRepoSession(targetRepoId, expectedGen)) {
        return {
          status: 'stale_session',
          tags: null,
          stateVersion: null,
          error: null,
        };
      }
      if (reqSeq !== tagsFetchSeq) {
        return {
          status: 'superseded',
          tags: null,
          stateVersion: null,
          error: null,
        };
      }
      if (response.repoId !== targetRepoId) {
        const mismatchErr: CommandError = {
          code: 'StaleState',
          message: '标签列表响应所属仓库与当前活跃仓库不匹配，已忽略。',
          retryable: true,
          details: { expectedRepoId: targetRepoId, actualRepoId: response.repoId },
        };
        deps.setTagsState({
          repoId: targetRepoId,
          tags: null,
          stateVersion: deps.getTagsStateVersion(),
          loading: false,
          error: mismatchErr.message,
        });
        return {
          status: 'failed',
          tags: null,
          stateVersion: null,
          error: mismatchErr,
        };
      }

      const currentVersion =
        deps.getTagsRepoId() === targetRepoId
          ? (deps.getTagsStateVersion() ?? 0)
          : 0;
      const minExpectedVersion = Math.max(
        currentVersion,
        repoStore.snapshot?.repoId === targetRepoId
          ? repoStore.snapshot.stateVersion
          : 0,
      );
      if (
        minExpectedVersion > 0 &&
        response.stateVersion > 0 &&
        response.stateVersion < minExpectedVersion
      ) {
        if (reqSeq === tagsFetchSeq) {
          deps.setTagsState({
            repoId: targetRepoId,
            tags: null,
            stateVersion: deps.getTagsStateVersion(),
            loading: false,
            error: null,
          });
        }
        return {
          status: 'superseded',
          tags: null,
          stateVersion: null,
          error: null,
        };
      }

      deps.setTagsState({
        repoId: targetRepoId,
        tags: response.tags,
        stateVersion: response.stateVersion,
        loading: false,
        error: null,
      });
      return {
        status: 'accepted',
        tags: response.tags,
        stateVersion: response.stateVersion,
        error: null,
      };
    } catch (err) {
      if (!deps.isSameActiveRepoSession(targetRepoId, expectedGen)) {
        return {
          status: 'stale_session',
          tags: null,
          stateVersion: null,
          error: null,
        };
      }
      if (reqSeq !== tagsFetchSeq) {
        return {
          status: 'superseded',
          tags: null,
          stateVersion: null,
          error: null,
        };
      }
      const normalized = sanitize(normalizeCommandError(err));
      if (
        options?.silentFallbackOnUnsupported !== false &&
        isGracefulFallbackLoadError(normalized)
      ) {
        deps.setTagsState({
          repoId: null,
          tags: null,
          stateVersion: null,
          loading: false,
          error: null,
        });
        return {
          status: 'unavailable',
          tags: null,
          stateVersion: null,
          error: null,
        };
      }
      deps.setTagsState({
        repoId: targetRepoId,
        tags: null,
        stateVersion: deps.getTagsStateVersion(),
        loading: false,
        error: normalized.message,
      });
      return {
        status: 'failed',
        tags: null,
        stateVersion: null,
        error: normalized,
      };
    }
  }

  /** 写操作直返最新远端列表时原子同步并推进序号，防止旧在途读回盖新状态 */
  function acceptTransactionalRemotes(
    targetRepoId: string,
    capturedGen: number,
    remotes: readonly RemoteEntry[],
    stateVersion: number,
  ): boolean {
    if (!deps.isSameActiveRepoSession(targetRepoId, capturedGen)) {
      return false;
    }
    remotesFetchSeq += 1;
    deps.setRemotesState({
      repoId: targetRepoId,
      remotes: [...remotes],
      stateVersion,
      loading: false,
      error: null,
    });
    return true;
  }

  /** 切仓或关闭仓库时立即递增序号作废所有旧在途远端/标签加载响应，并清空缓存 */
  function resetForRepoSwitch(): void {
    remotesFetchSeq += 1;
    tagsFetchSeq += 1;
    deps.setRemotesState({
      repoId: null,
      remotes: null,
      stateVersion: null,
      loading: false,
      error: null,
    });
    deps.setTagsState({
      repoId: null,
      tags: null,
      stateVersion: null,
      loading: false,
      error: null,
    });
  }

  /**
   * 仅清理与当前活跃仓库不匹配的远端/标签状态（供 `$effect` 切仓/关仓清理安全调用）：
   * - 关仓（`activeRepoId === null`）时无条件全清并递增序号；
   * - 切仓至新仓时，若新仓已由 `snapshotSync` 同步发起在途加载（`repoId === activeRepoId`），绝不误作废新仓请求。
   */
  function clearIfRepoMismatch(activeRepoId: string | null): void {
    if (activeRepoId === null) {
      resetForRepoSwitch();
      return;
    }
    if (deps.getRemotesRepoId() !== activeRepoId) {
      remotesFetchSeq += 1;
      deps.setRemotesState({
        repoId: null,
        remotes: null,
        stateVersion: null,
        loading: false,
        error: null,
      });
    }
    if (deps.getTagsRepoId() !== activeRepoId) {
      tagsFetchSeq += 1;
      deps.setTagsState({
        repoId: null,
        tags: null,
        stateVersion: null,
        loading: false,
        error: null,
      });
    }
  }

  return {
    loadRemotesForActiveRepo,
    loadTagsForActiveRepo,
    acceptTransactionalRemotes,
    resetForRepoSwitch,
    clearIfRepoMismatch,
  };
}

/** 远端与标签只读加载器返回类型 */
export type RemotesTagsLoader = ReturnType<typeof createRemotesTagsLoader>;
