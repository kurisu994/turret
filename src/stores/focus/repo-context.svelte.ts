// 仓库级焦点上下文、跨仓代际隔离、快照同步与各栏选区状态管理

import type {
  AllowedActions,
  HeadKind,
  RepoOperationKind,
  RepoSnapshot,
} from '$lib/ipc';
import {
  resolveExplicitFilePathsCopy,
  resolveExplicitSidebarRefCopy,
} from './copy-target';
import { EMPTY_ALLOWED_ACTIONS } from './types';
import type {
  ActionCapabilityContext,
  RepoFocusFlags,
  SidebarSelectionItem,
  SyncRepoSnapshotOptions,
} from './types';

/** 仓库焦点上下文子控制器配置项 */
export interface RepoFocusContextOptions {
  /** 切换仓库、关闭仓库或重置状态时触发，用于立即清空旧仓在途动作互斥记录 */
  onInvalidateInFlight?: () => void;
}

/**
 * 创建仓库级焦点上下文与跨仓隔离选区控制器：
 * - 维护仓库能力快照（HEAD 类型、进行中操作、冲突数、`allowedActions`、上游与忙碌态）；
 * - 维护侧边栏、文件列表、Diff 行、提交详情与文本输入选区，并提供不越界劫持 `edit.copy` 的显式复制读取方法；
 * - 切换仓库或关闭仓库时递增 `selectionGeneration` 并立即清空旧仓全部选区与在途动作，严防跨仓污染。
 */
export function createRepoFocusContext(options: RepoFocusContextOptions = {}) {
  let activeRepoId = $state<string | null>(null);
  let selectionGeneration = $state<number>(1);

  let selectedSidebarItem = $state<SidebarSelectionItem | null>(null);
  let selectedFilePaths = $state<readonly string[]>([]);
  let selectedDiffLines = $state<readonly string[]>([]);
  let selectedCommitDetailsText = $state<string>('');
  let selectedText = $state<string>('');

  let hasRepo = $state<boolean>(false);
  let headKind = $state<HeadKind | null>(null);
  let operationKind = $state<RepoOperationKind>('None');
  let operationStep = $state<number | null>(null);
  let operationTotal = $state<number | null>(null);
  let conflictCount = $state<number>(0);
  let allowedActions = $state<AllowedActions>({ ...EMPTY_ALLOWED_ACTIONS });
  let hasUpstream = $state<boolean>(false);
  let isBusy = $state<boolean>(false);

  const hasStagedChanges = $derived<boolean>(
    hasRepo && allowedActions.hasStagedChanges,
  );
  const hasUnstagedChanges = $derived<boolean>(hasRepo && allowedActions.canStage);
  const hasActiveOperation = $derived<boolean>(hasRepo && operationKind !== 'None');

  const actionCapabilities = $derived<ActionCapabilityContext>({
    allowedActions,
    operationKind,
    conflictCount,
    headKind,
  });

  /** 清空当前仓库全部栏位选区并通知外部清理旧仓在途动作记录 */
  function clearRepoSelectionsAndInFlight(): void {
    selectedSidebarItem = null;
    selectedFilePaths = [];
    selectedDiffLines = [];
    selectedCommitDetailsText = '';
    selectedText = '';
    options.onInvalidateInFlight?.();
  }

  /** 将仓库级能力与流程状态字段重置为无仓默认值（不含 hasUpstream / isBusy） */
  function resetRepoCapabilityFields(): void {
    hasRepo = false;
    headKind = null;
    operationKind = 'None';
    operationStep = null;
    operationTotal = null;
    conflictCount = 0;
    allowedActions = { ...EMPTY_ALLOWED_ACTIONS };
  }

  /** 更新侧边栏当前选中项 */
  function setSelectedSidebarItem(item: SidebarSelectionItem | null): void {
    selectedSidebarItem = item;
  }

  /** 更新文件列表当前选中路径集合（浅拷贝隔离外部数组引用） */
  function setSelectedFilePaths(paths: readonly string[]): void {
    selectedFilePaths = [...paths];
  }

  /** 更新 Diff 检视区当前选中行文本集合 */
  function setSelectedDiffLines(lines: readonly string[]): void {
    selectedDiffLines = [...lines];
  }

  /** 更新提交详情区当前可复制文本 */
  function setSelectedCommitDetailsText(text: string): void {
    selectedCommitDetailsText = text;
  }

  /** 更新文本输入框当前选中文本 */
  function setSelectedText(text: string): void {
    selectedText = text;
  }

  /** 切换当前活跃仓库（或关闭为 null）：递增选择代际并立即清空旧仓所有选区与在途动作 */
  function switchRepo(nextRepoId: string | null): number {
    if (nextRepoId === activeRepoId) {
      return selectionGeneration;
    }

    selectionGeneration += 1;
    activeRepoId = nextRepoId;
    clearRepoSelectionsAndInFlight();
    resetRepoCapabilityFields();
    hasUpstream = false;
    isBusy = false;
    return selectionGeneration;
  }

  /** 按补丁局部更新仓库级上下文标志与逐动作能力 */
  function setRepoState(patch: Partial<RepoFocusFlags>): void {
    if (patch.hasRepo === false) {
      resetRepoCapabilityFields();
      hasUpstream = patch.hasUpstream ?? false;
      if (patch.isBusy !== undefined) {
        isBusy = patch.isBusy;
      }
      return;
    }

    if (patch.hasRepo === true) {
      hasRepo = true;
    }
    if (patch.headKind !== undefined) {
      headKind = patch.headKind;
    }
    if (patch.operationKind !== undefined) {
      operationKind = patch.operationKind;
    } else if (patch.hasActiveOperation === false) {
      operationKind = 'None';
    }
    if (patch.conflictCount !== undefined) {
      conflictCount = Math.max(0, patch.conflictCount);
    }

    const nextAllowed: AllowedActions = {
      ...allowedActions,
      ...(patch.allowedActions ?? {}),
    };
    if (
      patch.hasStagedChanges !== undefined &&
      patch.allowedActions?.hasStagedChanges === undefined
    ) {
      nextAllowed.hasStagedChanges = patch.hasStagedChanges;
      if (patch.allowedActions?.canUnstage === undefined) {
        nextAllowed.canUnstage = patch.hasStagedChanges;
      }
    }
    if (
      patch.hasUnstagedChanges !== undefined &&
      patch.allowedActions?.canStage === undefined
    ) {
      nextAllowed.canStage = patch.hasUnstagedChanges;
    }
    allowedActions = nextAllowed;

    if (patch.hasUpstream !== undefined) {
      hasUpstream = patch.hasUpstream;
    }
    if (patch.isBusy !== undefined) {
      isBusy = patch.isBusy;
    }
  }

  /** 设置仓库操作忙碌标志 */
  function setBusy(busy: boolean): void {
    isBusy = busy;
  }

  /**
   * 从 RepoSnapshot 同步仓库级上下文与逐动作能力：
   * - snapshot 为 null 或 repoId 切换时：递增 selectionGeneration 并立即清空旧仓选区、侧栏选中与 in-flight 状态；
   * - 同仓刷新（repoId 相同）时：按快照最新文件清单做存在性校正，保留仍然有效的选中项。
   */
  function syncFromRepoSnapshot(
    snapshot: RepoSnapshot | null,
    syncOptions: SyncRepoSnapshotOptions = {},
  ): void {
    if (snapshot === null) {
      if (activeRepoId !== null || hasRepo) {
        selectionGeneration += 1;
      }
      activeRepoId = null;
      resetRepoCapabilityFields();
      hasUpstream = syncOptions.hasUpstream ?? false;
      isBusy = syncOptions.isBusy ?? false;
      clearRepoSelectionsAndInFlight();
      return;
    }

    const isRepoSwitch = activeRepoId !== snapshot.repoId;
    if (isRepoSwitch) {
      selectionGeneration += 1;
      activeRepoId = snapshot.repoId;
      clearRepoSelectionsAndInFlight();
      hasUpstream = syncOptions.hasUpstream ?? false;
      isBusy = syncOptions.isBusy ?? false;
    } else {
      if (syncOptions.hasUpstream !== undefined) {
        hasUpstream = syncOptions.hasUpstream;
      }
      if (syncOptions.isBusy !== undefined) {
        isBusy = syncOptions.isBusy;
      }
    }

    hasRepo = true;
    headKind = snapshot.headKind;
    operationKind = snapshot.operationKind;
    operationStep = snapshot.operationStep;
    operationTotal = snapshot.operationTotal;
    conflictCount = snapshot.conflictCount;
    allowedActions = { ...snapshot.allowedActions };

    if (!isRepoSwitch && (syncOptions.pruneSelection ?? true)) {
      const validPaths = new Set(snapshot.files.map((file) => file.repoPath));
      const nextSelectedPaths = selectedFilePaths.filter((filePath) =>
        validPaths.has(filePath),
      );
      selectedFilePaths = nextSelectedPaths;
      if (nextSelectedPaths.length === 0) {
        selectedDiffLines = [];
      }
    }
  }

  /** 独立的当前选中文件路径复制读取方法（不劫持 edit.copy、不修改选中态） */
  function getExplicitCopyableFilePaths(): string | null {
    return resolveExplicitFilePathsCopy(selectedFilePaths);
  }

  /** 独立的侧边栏 Git 引用名复制读取方法（不劫持 edit.copy、不修改当前选中项） */
  function getExplicitCopyableSidebarRef(
    item: SidebarSelectionItem | null = selectedSidebarItem,
  ): string | null {
    return resolveExplicitSidebarRefCopy(item);
  }

  /** 重置仓库上下文与全部栏位选区，并递增选择代际 */
  function reset(): void {
    selectionGeneration += 1;
    activeRepoId = null;
    clearRepoSelectionsAndInFlight();
    resetRepoCapabilityFields();
    hasUpstream = false;
    isBusy = false;
  }

  return {
    get repoId() {
      return activeRepoId;
    },
    get selectionGeneration() {
      return selectionGeneration;
    },
    get headKind() {
      return headKind;
    },
    get operationKind() {
      return operationKind;
    },
    get operationStep() {
      return operationStep;
    },
    get operationTotal() {
      return operationTotal;
    },
    get conflictCount() {
      return conflictCount;
    },
    get allowedActions() {
      return allowedActions;
    },
    get selectedSidebarItem() {
      return selectedSidebarItem;
    },
    get selectedFilePaths() {
      return selectedFilePaths;
    },
    get selectedDiffLines() {
      return selectedDiffLines;
    },
    get selectedCommitDetailsText() {
      return selectedCommitDetailsText;
    },
    get selectedText() {
      return selectedText;
    },
    get hasRepo() {
      return hasRepo;
    },
    get hasStagedChanges() {
      return hasStagedChanges;
    },
    get hasUnstagedChanges() {
      return hasUnstagedChanges;
    },
    get hasActiveOperation() {
      return hasActiveOperation;
    },
    get hasUpstream() {
      return hasUpstream;
    },
    get isBusy() {
      return isBusy;
    },
    get actionCapabilities() {
      return actionCapabilities;
    },
    setSelectedSidebarItem,
    setSelectedFilePaths,
    setSelectedDiffLines,
    setSelectedCommitDetailsText,
    setSelectedText,
    switchRepo,
    setRepoState,
    setBusy,
    syncFromRepoSnapshot,
    getExplicitCopyableFilePaths,
    getExplicitCopyableSidebarRef,
    reset,
  };
}

export type RepoFocusContext = ReturnType<typeof createRepoFocusContext>;
