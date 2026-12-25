// 草稿 Store 跨切片仓库生命周期协调（切仓封存/恢复、Index/HEAD 漂移、快照同步、关仓、销毁与重置）

import type { RepoSnapshot } from '$lib/ipc';
import type { AiStreamProtocol } from './ai-stream-protocol';
import type { AiStreamSession } from './ai-stream-session.svelte';
import type { AmendController } from './amend-controller.svelte';
import type { CommitWorkflow } from './commit-workflow.svelte';
import type { DraftEditorState } from './draft-editor.svelte';
import { isFiniteNumber } from './primitives';

/** 跨切片仓库生命周期协调器所需的子控制器引用 */
export interface DraftRepoLifecycleDeps {
  readonly editor: DraftEditorState;
  readonly amendCtrl: AmendController;
  readonly aiSession: AiStreamSession;
  readonly aiProtocol: AiStreamProtocol;
  readonly commitCtrl: CommitWorkflow;
  readonly persistAllSlots: () => void;
}

/**
 * 创建草稿 Store 的跨切片仓库生命周期协调器：
 * 统一编排切仓封存/加载（A->B->A 零丢稿）、Index/HEAD 漂移响应、窗口归属切换、关仓、销毁与重置。
 */
export function createDraftRepoLifecycle(deps: DraftRepoLifecycleDeps) {
  const { editor, amendCtrl, aiSession, aiProtocol, commitCtrl, persistAllSlots } = deps;

  /** 同步仓库快照的 HEAD 类型、进行中操作与冲突数（不触发切仓） */
  function syncRepoMetadata(snapshot: RepoSnapshot | null): void {
    if (snapshot === null || editor.repoId !== snapshot.repoId) {
      return;
    }
    const metadataChanged = editor.applySnapshotMetadata(snapshot);
    amendCtrl.handleRepoMetadataSynced(snapshot, metadataChanged);
  }

  /** 更新当前 Store 所属窗口标识；窗口归属变化时立即中止或作废在途 AI 请求（P1-16） */
  function setWindowId(nextWindowId: string): void {
    const trimmed = nextWindowId.trim();
    if (trimmed.length === 0 || trimmed === editor.windowId) {
      return;
    }
    aiProtocol.abortForScopeChange('repo_switch');
    editor.setWindowIdRaw(trimmed);
  }

  /** 暂存区 indexVersion 变化时立即使旧版 AI 流式预览失效并取消进行中的底层请求 */
  function onIndexVersionChanged(newIndexVersion: number): void {
    if (!isFiniteNumber(newIndexVersion)) {
      return;
    }
    editor.setKnownIndexVersion(newIndexVersion);
    aiProtocol.handleIndexVersionChanged(newIndexVersion);
    persistAllSlots();
  }

  /** HEAD/base OID 漂移时立即中止旧 AI 流并作废旧预览，并在 Amend 模式下进入漂移确认门控 */
  function onHeadOidChanged(newHeadOid: string | null): void {
    const { normalizedNext, prevKnown, wasKnown } =
      editor.updateKnownHeadOid(newHeadOid);
    const headActuallyChanged =
      (wasKnown && prevKnown !== normalizedNext) ||
      (amendCtrl.amendBaseline !== null &&
        amendCtrl.amendBaseline.headOid !== normalizedNext);

    if (headActuallyChanged) {
      amendCtrl.handleHeadDrift(prevKnown, normalizedNext);
    }

    aiProtocol.handleHeadOidChanged(normalizedNext, headActuallyChanged);
    persistAllSlots();
  }

  /** 切换仓库时封存原仓独立草稿槽并恢复目标仓草稿槽，同时立即作废进行中的流式预览与旧仓在途提交 */
  function resetForRepoSwitch(
    newRepoId: string | null,
    nextIndexVersion?: number | null,
    nextHeadOid?: string | null,
  ): void {
    if (newRepoId === editor.repoId) {
      if (isFiniteNumber(nextIndexVersion)) {
        if (editor.knownIndexVersion === null) {
          editor.setKnownIndexVersion(nextIndexVersion);
          persistAllSlots();
        } else if (editor.knownIndexVersion !== nextIndexVersion) {
          onIndexVersionChanged(nextIndexVersion);
        }
      }
      if (nextHeadOid !== undefined) {
        onHeadOidChanged(nextHeadOid);
      }
      return;
    }

    // 先中止进行中的 AI 流（direct 模式下先恢复原仓原稿），再封存原仓各领域槽位，确保 A->B->A 零丢稿且绝不串仓
    aiProtocol.abortForScopeChange('repo_switch');
    persistAllSlots();

    editor.bumpRepoSwitchGeneration();
    amendCtrl.cancelPendingRequests();
    aiSession.clearPreviewState();
    commitCtrl.clearInFlightForRepoSwitch();

    const switchInfo = editor.switchRepoSlot(newRepoId, nextIndexVersion, nextHeadOid);
    amendCtrl.loadSlot(newRepoId);
    commitCtrl.loadSlot(newRepoId);

    if (newRepoId === null) {
      return;
    }

    if (switchInfo.nextHasHeadOid) {
      // 切仓回切原仓时检测离开期间 HEAD 是否已经发生外部漂移（R1-P1-01）
      const headChangedWhileAway =
        (switchInfo.prevSlotHadHeadOid &&
          switchInfo.prevSlotHeadOid !== switchInfo.normalizedNextHeadOid) ||
        (amendCtrl.amendBaseline !== null &&
          amendCtrl.amendBaseline.headOid !== switchInfo.normalizedNextHeadOid);
      if (headChangedWhileAway) {
        amendCtrl.handleHeadDrift(
          switchInfo.prevSlotHeadOid,
          switchInfo.normalizedNextHeadOid,
        );
        return;
      }
    }

    if (switchInfo.slotUpdated) {
      persistAllSlots();
    }
  }

  /** 按外部 RepoSnapshot 同步仓库归属、indexVersion、HEAD OID 与操作/冲突元数据 */
  function syncRepoSnapshot(nextSnapshot: RepoSnapshot | null): void {
    if (nextSnapshot === null) {
      resetForRepoSwitch(null);
      return;
    }
    if (editor.repoId !== nextSnapshot.repoId) {
      resetForRepoSwitch(
        nextSnapshot.repoId,
        nextSnapshot.indexVersion,
        nextSnapshot.headOid,
      );
      syncRepoMetadata(nextSnapshot);
      return;
    }
    if (editor.knownIndexVersion === null) {
      editor.setKnownIndexVersion(nextSnapshot.indexVersion);
      persistAllSlots();
    } else if (editor.knownIndexVersion !== nextSnapshot.indexVersion) {
      onIndexVersionChanged(nextSnapshot.indexVersion);
    }
    syncRepoMetadata(nextSnapshot);
    onHeadOidChanged(nextSnapshot.headOid);
  }

  /** 关闭指定仓库或当前仓库：主动中止并取消所属在途 AI 请求并释放通道（P1-16） */
  async function closeRepo(targetRepoId?: string | null): Promise<void> {
    const closingRepoId = targetRepoId ?? editor.repoId;
    if (closingRepoId === null || closingRepoId.trim().length === 0) {
      return;
    }
    if (editor.repoId === closingRepoId) {
      const pendingRequestId = aiSession.activeStream?.requestId ?? null;
      resetForRepoSwitch(null);
      await aiSession.awaitInFlightBackendCancel(pendingRequestId);
    }
  }

  /** 组件销毁或 Store 退场清理：主动取消并释放所有在途 AI 请求、宽限定时器与 Channel */
  async function dispose(): Promise<void> {
    if (editor.disposed) {
      return;
    }
    editor.setDisposed(true);
    amendCtrl.cancelPendingRequests();
    aiSession.registry.clearAllTerminalGraceTimers();
    const pendingRequestId = aiSession.activeStream?.requestId ?? null;
    aiProtocol.abortForScopeChange('disposed');
    aiSession.clearPreviewState();
    await aiSession.awaitInFlightBackendCancel(pendingRequestId);
    aiSession.registry.releaseAllTrackedSessions();
  }

  /** 完整重置全部仓库草稿槽、请求历史、宽限定时器与流式预览状态 */
  function reset(): void {
    amendCtrl.resetAll();
    aiSession.resetAll();
    commitCtrl.resetAll();
    editor.resetAll();
  }

  return {
    syncRepoMetadata,
    setWindowId,
    onIndexVersionChanged,
    onHeadOidChanged,
    resetForRepoSwitch,
    syncRepoSnapshot,
    closeRepo,
    dispose,
    reset,
  };
}
