import type { RepoSnapshot } from '$lib/ipc';
import type { RepoStore } from '$stores/repo.svelte';

// 窗口冷启动按 windowLabel 恢复绑定仓库与默认布局（11A P1-04）。

  /**
   * 窗口冷启动引导：按当前窗口标签向后端拉取绑定仓库初始快照（11A P1-04）。
   * - 若后端已为当前窗口绑定仓库，立即同步关联 Store 与单仓布局；
   * - 若当前窗口尚未绑定仓库，保持空仓态并回退加载全局默认布局。
   */
  export async function bootstrapWindowRepositoryOnStartup(params: {
    windowLabel: string;
    isMounted: () => boolean;
    repo: Pick<
      RepoStore,
      'activeRepoId' | 'selectionGeneration' | 'bootstrapApp' | 'loadBoundRepoForWindow'
    >;
    onBoundSnapshotLoaded: (snapshot: RepoSnapshot) => void;
    onFallbackNoRepoLayout: (selectionGeneration: number) => void | Promise<void>;
  }): Promise<RepoSnapshot | null> {
    await params.repo.bootstrapApp().catch(() => null);
    if (!params.isMounted() || params.repo.activeRepoId !== null) {
      return null;
    }

    const boundSnapshot = await params.repo.loadBoundRepoForWindow(params.windowLabel);
    if (!params.isMounted()) {
      return null;
    }

    if (boundSnapshot !== null) {
      params.onBoundSnapshotLoaded(boundSnapshot);
      return boundSnapshot;
    }

    if (params.repo.activeRepoId === null) {
      await params.onFallbackNoRepoLayout(params.repo.selectionGeneration);
    }
    return null;
  }
