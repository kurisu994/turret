import { normalizeCommandError } from '$lib/ipc';
import type { AllowedActions, CommandError, FileStatusEntry } from '$lib/ipc';
import {
  resolveSpaceToggleAction,
  resolveToggleTargetPaths,
  evaluateFileStageToggleEligibility,
} from './fileListModel';
import {
  evaluateDirectoryStageToggleEligibility,
  resolveDirectoryToggleIntent,
  resolveDirectoryToggleTargetPaths,
} from './fileListDirModel';
import type {
  FileListBulkActionKind,
  FileListActionState,
  FileListActionResult,
  FileListToggleActionOptions,
  FileListBulkActionOptions,
  FileListActionHandlers,
  FileListActionCoordinator,
  FileListVisibleDirRow,
} from './fileListModel';
import { getStageablePaths, getUnstageablePaths } from './fileListTree';

/** 创建文件列表异步动作协调器：基于仓库代际与请求令牌隔离跨仓异步回调、按令牌精细管理 pending 并绝不显示假勾选 */
export function createFileListActionCoordinator(
  onStateChange?: (state: FileListActionState) => void,
): FileListActionCoordinator {
  let generation = 1;
  let activeRepoId: string | null = null;
  let repoBound = false;
  let nextTokenSeq = 0;
  const pendingByToken = new Map<number, readonly string[]>();
  let pendingBulkToken: number | null = null;
  let pendingBulkAction: FileListBulkActionKind | null = null;
  let lastActionError: CommandError | null = null;

  const collectPendingPaths = (): string[] => {
    const seen = new Set<string>();
    const collected: string[] = [];
    for (const tokenPaths of pendingByToken.values()) {
      for (const p of tokenPaths) {
        if (!seen.has(p)) {
          seen.add(p);
          collected.push(p);
        }
      }
    }
    return collected;
  };

  const hasPendingPath = (repoPath: string): boolean => {
    if (pendingBulkAction !== null) {
      return true;
    }
    for (const tokenPaths of pendingByToken.values()) {
      if (tokenPaths.includes(repoPath)) {
        return true;
      }
    }
    return false;
  };

  const hasAnyPendingPath = (paths: readonly string[]): boolean => {
    if (pendingBulkAction !== null) {
      return true;
    }
    for (const p of paths) {
      if (hasPendingPath(p)) {
        return true;
      }
    }
    return false;
  };

  const snapshotState = (): FileListActionState => ({
    generation,
    repoId: activeRepoId,
    pendingPaths: collectPendingPaths(),
    pendingBulkAction,
    lastActionError,
    optimisticCheckboxMutated: false,
  });

  const emit = (): void => {
    onStateChange?.(snapshotState());
  };

  const resetInternal = (nextRepoId?: string | null, bindRepo = false): number => {
    generation += 1;
    if (nextRepoId !== undefined) {
      activeRepoId = nextRepoId;
      if (bindRepo) {
        repoBound = true;
      }
    }
    pendingByToken.clear();
    pendingBulkToken = null;
    pendingBulkAction = null;
    lastActionError = null;
    emit();
    return generation;
  };

  const resolveRequestRepo = (
    explicitRepoId: string | null | undefined,
  ): { valid: boolean; repoId: string | null } => {
    if (explicitRepoId === undefined) {
      return { valid: true, repoId: activeRepoId };
    }
    if (repoBound && explicitRepoId !== activeRepoId) {
      return { valid: false, repoId: explicitRepoId };
    }
    if (!repoBound && explicitRepoId !== activeRepoId) {
      if (pendingByToken.size > 0 || pendingBulkToken !== null) {
        return { valid: false, repoId: explicitRepoId };
      }
      activeRepoId = explicitRepoId;
    }
    return { valid: true, repoId: explicitRepoId };
  };

  const resolveHasRepo = (
    explicitHasRepo: boolean | undefined,
    explicitRepoId: string | null | undefined,
  ): boolean => {
    if (explicitHasRepo !== undefined) {
      return explicitHasRepo;
    }
    if (explicitRepoId !== undefined) {
      return explicitRepoId !== null && explicitRepoId.trim().length > 0;
    }
    if (repoBound) {
      return activeRepoId !== null && activeRepoId.trim().length > 0;
    }
    return true;
  };

  return {
    getState: snapshotState,

    getGeneration(): number {
      return generation;
    },

    getRepoId(): string | null {
      return activeRepoId;
    },

    setRepoId(repoId: string | null): number {
      const wasBound = repoBound;
      repoBound = true;
      if (!wasBound && repoId === activeRepoId) {
        return generation;
      }
      if (repoId !== activeRepoId) {
        return resetInternal(repoId, true);
      }
      return generation;
    },

    isPathPending(repoPath: string): boolean {
      return hasPendingPath(repoPath);
    },

    async runStageToggle(
      entry: FileStatusEntry,
      handlers: Pick<FileListActionHandlers, 'onStagePaths' | 'onUnstagePaths'>,
      options?: FileListToggleActionOptions,
    ): Promise<FileListActionResult> {
      const intent = resolveSpaceToggleAction(entry);
      const targetPaths = resolveToggleTargetPaths(entry, intent);

      const repoCheck = resolveRequestRepo(options?.repoId);
      if (!repoCheck.valid) {
        return {
          ok: false,
          skipped: true,
          stale: true,
          intent,
          paths: targetPaths,
          error: null,
        };
      }

      const runner =
        intent === 'stage' ? handlers.onStagePaths : handlers.onUnstagePaths;
      const eligibility = evaluateFileStageToggleEligibility({
        entry,
        hasRepo: resolveHasRepo(options?.hasRepo, options?.repoId),
        allowedActions: options?.allowedActions,
        isBusy: options?.isBusy ?? false,
        isPending: pendingBulkToken !== null || hasAnyPendingPath(targetPaths),
        hasHandler: Boolean(runner),
        requireSelected: options?.requireSelected ?? false,
        selectedPath: options?.selectedPath,
      });

      if (!eligibility.allowed || !runner || targetPaths.length === 0) {
        return {
          ok: false,
          skipped: true,
          stale: false,
          intent,
          paths: targetPaths,
          error: null,
        };
      }

      const requestGeneration = generation;
      const requestRepoId = repoCheck.repoId;
      const token = ++nextTokenSeq;
      pendingByToken.set(token, targetPaths);
      lastActionError = null;
      emit();

      try {
        await runner([...targetPaths]);
        if (
          requestGeneration !== generation ||
          activeRepoId !== requestRepoId ||
          !pendingByToken.has(token)
        ) {
          return {
            ok: false,
            skipped: false,
            stale: true,
            intent,
            paths: targetPaths,
            error: null,
          };
        }
        pendingByToken.delete(token);
        lastActionError = null;
        emit();
        return {
          ok: true,
          skipped: false,
          stale: false,
          intent,
          paths: targetPaths,
          error: null,
        };
      } catch (err) {
        const normalized = normalizeCommandError(err);
        if (
          requestGeneration !== generation ||
          activeRepoId !== requestRepoId ||
          !pendingByToken.has(token)
        ) {
          return {
            ok: false,
            skipped: false,
            stale: true,
            intent,
            paths: targetPaths,
            error: normalized,
          };
        }
        pendingByToken.delete(token);
        lastActionError = normalized;
        emit();
        return {
          ok: false,
          skipped: false,
          stale: false,
          intent,
          paths: targetPaths,
          error: normalized,
        };
      }
    },

    async runDirectoryStageToggle(
      dirRow: Pick<
        FileListVisibleDirRow,
        'dirPath' | 'checkboxState' | 'stageablePaths' | 'unstageablePaths'
      >,
      handlers: Pick<FileListActionHandlers, 'onStagePaths' | 'onUnstagePaths'>,
      options?: Omit<FileListToggleActionOptions, 'requireSelected' | 'selectedPath'>,
    ): Promise<FileListActionResult> {
      const intent = resolveDirectoryToggleIntent(dirRow.checkboxState);
      const targetPaths = resolveDirectoryToggleTargetPaths(
        dirRow.checkboxState,
        dirRow.stageablePaths,
        dirRow.unstageablePaths,
      );

      const repoCheck = resolveRequestRepo(options?.repoId);
      if (!repoCheck.valid) {
        return {
          ok: false,
          skipped: true,
          stale: true,
          intent,
          paths: targetPaths,
          error: null,
        };
      }

      const runner =
        intent === 'stage' ? handlers.onStagePaths : handlers.onUnstagePaths;
      const eligibility = evaluateDirectoryStageToggleEligibility({
        dirPath: dirRow.dirPath,
        checkboxState: dirRow.checkboxState,
        stageablePaths: dirRow.stageablePaths,
        unstageablePaths: dirRow.unstageablePaths,
        hasRepo: resolveHasRepo(options?.hasRepo, options?.repoId),
        allowedActions: options?.allowedActions,
        isBusy: options?.isBusy ?? false,
        isPending: pendingBulkToken !== null || hasAnyPendingPath(targetPaths),
        hasStageHandler: Boolean(handlers.onStagePaths),
        hasUnstageHandler: Boolean(handlers.onUnstagePaths),
      });

      if (!eligibility.allowed || !runner || targetPaths.length === 0) {
        return {
          ok: false,
          skipped: true,
          stale: false,
          intent,
          paths: targetPaths,
          error: null,
        };
      }

      const requestGeneration = generation;
      const requestRepoId = repoCheck.repoId;
      const token = ++nextTokenSeq;
      pendingByToken.set(token, targetPaths);
      lastActionError = null;
      emit();

      try {
        await runner([...targetPaths]);
        if (
          requestGeneration !== generation ||
          activeRepoId !== requestRepoId ||
          !pendingByToken.has(token)
        ) {
          return {
            ok: false,
            skipped: false,
            stale: true,
            intent,
            paths: targetPaths,
            error: null,
          };
        }
        pendingByToken.delete(token);
        lastActionError = null;
        emit();
        return {
          ok: true,
          skipped: false,
          stale: false,
          intent,
          paths: targetPaths,
          error: null,
        };
      } catch (err) {
        const normalized = normalizeCommandError(err);
        if (
          requestGeneration !== generation ||
          activeRepoId !== requestRepoId ||
          !pendingByToken.has(token)
        ) {
          return {
            ok: false,
            skipped: false,
            stale: true,
            intent,
            paths: targetPaths,
            error: normalized,
          };
        }
        pendingByToken.delete(token);
        lastActionError = normalized;
        emit();
        return {
          ok: false,
          skipped: false,
          stale: false,
          intent,
          paths: targetPaths,
          error: normalized,
        };
      }
    },

    async runStageAll(
      files: readonly FileStatusEntry[],
      allowedActions: AllowedActions | undefined,
      onStageAll: FileListActionHandlers['onStageAll'],
      options?: FileListBulkActionOptions,
    ): Promise<FileListActionResult> {
      const targetPaths = getStageablePaths(files);
      const repoCheck = resolveRequestRepo(options?.repoId);
      if (!repoCheck.valid) {
        return {
          ok: false,
          skipped: true,
          stale: true,
          intent: 'stage_all',
          paths: targetPaths,
          error: null,
        };
      }

      const hasRepo = resolveHasRepo(options?.hasRepo, options?.repoId);
      const allowed = allowedActions ? allowedActions.canStage : targetPaths.length > 0;

      if (
        !hasRepo ||
        options?.isBusy === true ||
        !allowed ||
        targetPaths.length === 0 ||
        pendingBulkToken !== null ||
        pendingByToken.size > 0 ||
        !onStageAll
      ) {
        return {
          ok: false,
          skipped: true,
          stale: false,
          intent: 'stage_all',
          paths: targetPaths,
          error: null,
        };
      }

      const requestGeneration = generation;
      const requestRepoId = repoCheck.repoId;
      const token = ++nextTokenSeq;
      pendingBulkToken = token;
      pendingBulkAction = 'stage_all';
      pendingByToken.set(token, targetPaths);
      lastActionError = null;
      emit();

      try {
        await onStageAll([...targetPaths]);
        if (
          requestGeneration !== generation ||
          activeRepoId !== requestRepoId ||
          pendingBulkToken !== token ||
          !pendingByToken.has(token)
        ) {
          return {
            ok: false,
            skipped: false,
            stale: true,
            intent: 'stage_all',
            paths: targetPaths,
            error: null,
          };
        }
        pendingByToken.delete(token);
        pendingBulkToken = null;
        pendingBulkAction = null;
        lastActionError = null;
        emit();
        return {
          ok: true,
          skipped: false,
          stale: false,
          intent: 'stage_all',
          paths: targetPaths,
          error: null,
        };
      } catch (err) {
        const normalized = normalizeCommandError(err);
        if (
          requestGeneration !== generation ||
          activeRepoId !== requestRepoId ||
          pendingBulkToken !== token ||
          !pendingByToken.has(token)
        ) {
          return {
            ok: false,
            skipped: false,
            stale: true,
            intent: 'stage_all',
            paths: targetPaths,
            error: normalized,
          };
        }
        pendingByToken.delete(token);
        pendingBulkToken = null;
        pendingBulkAction = null;
        lastActionError = normalized;
        emit();
        return {
          ok: false,
          skipped: false,
          stale: false,
          intent: 'stage_all',
          paths: targetPaths,
          error: normalized,
        };
      }
    },

    async runUnstageAll(
      files: readonly FileStatusEntry[],
      allowedActions: AllowedActions | undefined,
      onUnstageAll: FileListActionHandlers['onUnstageAll'],
      options?: FileListBulkActionOptions,
    ): Promise<FileListActionResult> {
      const targetPaths = getUnstageablePaths(files);
      const repoCheck = resolveRequestRepo(options?.repoId);
      if (!repoCheck.valid) {
        return {
          ok: false,
          skipped: true,
          stale: true,
          intent: 'unstage_all',
          paths: targetPaths,
          error: null,
        };
      }

      const hasRepo = resolveHasRepo(options?.hasRepo, options?.repoId);
      const allowed = allowedActions
        ? allowedActions.canUnstage
        : targetPaths.length > 0;

      if (
        !hasRepo ||
        options?.isBusy === true ||
        !allowed ||
        targetPaths.length === 0 ||
        pendingBulkToken !== null ||
        pendingByToken.size > 0 ||
        !onUnstageAll
      ) {
        return {
          ok: false,
          skipped: true,
          stale: false,
          intent: 'unstage_all',
          paths: targetPaths,
          error: null,
        };
      }

      const requestGeneration = generation;
      const requestRepoId = repoCheck.repoId;
      const token = ++nextTokenSeq;
      pendingBulkToken = token;
      pendingBulkAction = 'unstage_all';
      pendingByToken.set(token, targetPaths);
      lastActionError = null;
      emit();

      try {
        await onUnstageAll([...targetPaths]);
        if (
          requestGeneration !== generation ||
          activeRepoId !== requestRepoId ||
          pendingBulkToken !== token ||
          !pendingByToken.has(token)
        ) {
          return {
            ok: false,
            skipped: false,
            stale: true,
            intent: 'unstage_all',
            paths: targetPaths,
            error: null,
          };
        }
        pendingByToken.delete(token);
        pendingBulkToken = null;
        pendingBulkAction = null;
        lastActionError = null;
        emit();
        return {
          ok: true,
          skipped: false,
          stale: false,
          intent: 'unstage_all',
          paths: targetPaths,
          error: null,
        };
      } catch (err) {
        const normalized = normalizeCommandError(err);
        if (
          requestGeneration !== generation ||
          activeRepoId !== requestRepoId ||
          pendingBulkToken !== token ||
          !pendingByToken.has(token)
        ) {
          return {
            ok: false,
            skipped: false,
            stale: true,
            intent: 'unstage_all',
            paths: targetPaths,
            error: normalized,
          };
        }
        pendingByToken.delete(token);
        pendingBulkToken = null;
        pendingBulkAction = null;
        lastActionError = normalized;
        emit();
        return {
          ok: false,
          skipped: false,
          stale: false,
          intent: 'unstage_all',
          paths: targetPaths,
          error: normalized,
        };
      }
    },

    clearError(): void {
      lastActionError = null;
      emit();
    },

    reset(nextRepoId?: string | null): void {
      resetInternal(nextRepoId, nextRepoId !== undefined);
    },
  };
}
