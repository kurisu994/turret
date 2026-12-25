// 仓库状态、平台标识与窗口布局 DTO 及三栏宽度换算

import type { CommandError } from './errors';

/** 目标操作系统标识 */
export type PlatformTarget = 'windows' | 'macos' | 'linux';

/** 仓库 HEAD 状态类型 */
export type HeadKind = 'Normal' | 'Unborn' | 'Detached';

/** 仓库进行中操作状态类型 */
export type RepoOperationKind =
  | 'None'
  | 'Merging'
  | 'Rebasing'
  | 'CherryPicking'
  | 'Reverting';

/** 单侧文件变更状态 */
export type FileChangeStatus =
  | 'Unmodified'
  | 'Untracked'
  | 'Added'
  | 'Modified'
  | 'Deleted'
  | 'Renamed'
  | 'Copied'
  | 'TypeChanged'
  | 'Conflicted';

/** 独立区分暂存区与工作区状态的文件条目 */
export interface FileStatusEntry {
  repoPath: string;
  displayPath: string;
  indexStatus: FileChangeStatus;
  worktreeStatus: FileChangeStatus;
  oldPath: string | null;
  isConflicted: boolean;
}

/** 当前状态下允许执行的操作能力集合（hasStagedChanges 与 canCommit 显式分离） */
export interface AllowedActions {
  hasStagedChanges: boolean;
  canCommit: boolean;
  canStage: boolean;
  canUnstage: boolean;
  canContinueOperation: boolean;
  canSkipOperation: boolean;
  canAbortOperation: boolean;
  canCreateBranchAtHead: boolean;
}

/** 单调版本化的仓库状态快照 */
export interface RepoSnapshot {
  repoId: string;
  worktreePath: string;
  gitDirPath: string;
  stateVersion: number;
  indexVersion: number;
  headKind: HeadKind;
  headBranch: string | null;
  headOid: string | null;
  operationKind: RepoOperationKind;
  operationStep: number | null;
  operationTotal: number | null;
  conflictCount: number;
  conflictedPaths: string[];
  files: FileStatusEntry[];
  allowedActions: AllowedActions;
}

/** 窗口类型 */
export type WindowKind = 'main' | 'bookmarks';

/** 窗口与三栏/Working Copy 分割布局持久化快照 */
export interface LayoutSnapshot {
  version: number;
  repoId: string | null;
  windowKind: WindowKind;
  displayId: string | null;
  x: number;
  y: number;
  width: number;
  height: number;
  sidebarWidth: number;
  rightPanelWidth: number;
  sidebarRatio: number;
  middleRatio: number;
  rightRatio: number;
  workingCopyComposerRatio: number;
  /** 可选单调递增写入序号，用于后端拒绝乱序旧保存覆盖新保存（默认布局不序列化以保持黄金契约兼容） */
  writeSequence?: number;
  /** 可选写入方窗口或 Store 实例唯一标识（多窗口乐观并发控制；默认布局不序列化以保持黄金契约兼容） */
  writerId?: string;
  /** 可选单调写入代次（跨窗口接管时严格递增；默认布局不序列化以保持黄金契约兼容） */
  writeEpoch?: number;
  /** 可选声明写入前读取/确认的基线写入方标识（P0-10 CAS 基线版本校验；默认布局不序列化） */
  expectedBaseWriterId?: string;
  /** 可选声明写入前读取/确认的基线写入代次（P0-10 CAS 基线版本校验；默认布局不序列化） */
  expectedBaseEpoch?: number;
  /** 可选声明写入前读取/确认的基线写入序号（P0-10 CAS 基线版本校验；默认布局不序列化） */
  expectedBaseSequence?: number;
}

/** 前后端同源冻结的主窗口默认布局常量 */
export const DEFAULT_MAIN_LAYOUT: LayoutSnapshot = {
  version: 1,
  repoId: null,
  windowKind: 'main',
  displayId: null,
  x: 0,
  y: 0,
  width: 1280,
  height: 800,
  sidebarWidth: 240,
  rightPanelWidth: 480,
  sidebarRatio: 0.1875,
  middleRatio: 0.4375,
  rightRatio: 0.375,
  workingCopyComposerRatio: 0.28,
};

/** 窗口与三栏最小宽度及分隔线总宽冻结常量 */
export const MIN_WINDOW_WIDTH = 900;
export const MIN_SIDEBAR_WIDTH = 160;
export const MIN_MIDDLE_WIDTH = 280;
export const MIN_RIGHT_PANEL_WIDTH = 260;
export const SPLITTER_TOTAL_WIDTH = 2;

/** 三栏像素宽度换算结果 */
export interface LayoutColumnWidths {
  sidebarWidth: number;
  middleWidth: number;
  rightWidth: number;
  splitterWidth: number;
}

/** 校验三栏比例和为 1.0 并按视口宽度换算且钳位最小列宽，保证总宽精确对齐 */
export function resolveLayoutColumnWidths(
  layout: LayoutSnapshot,
  viewportWidth: number = layout.width,
): LayoutColumnWidths {
  if (
    typeof viewportWidth !== 'number' ||
    !Number.isFinite(viewportWidth) ||
    viewportWidth < 0
  ) {
    const err: CommandError = {
      code: 'InvalidInput',
      message: `Invalid viewportWidth: ${String(viewportWidth)}`,
      retryable: false,
      details: { viewportWidth },
    };
    throw err;
  }

  const { sidebarRatio, middleRatio, rightRatio } = layout;
  const ratiosValid =
    typeof sidebarRatio === 'number' &&
    typeof middleRatio === 'number' &&
    typeof rightRatio === 'number' &&
    Number.isFinite(sidebarRatio) &&
    Number.isFinite(middleRatio) &&
    Number.isFinite(rightRatio) &&
    sidebarRatio > 0 &&
    middleRatio > 0 &&
    rightRatio > 0 &&
    Math.abs(sidebarRatio + middleRatio + rightRatio - 1.0) <= 1e-6;

  if (!ratiosValid) {
    const err: CommandError = {
      code: 'InvalidInput',
      message: 'Layout ratios must be positive finite numbers summing to 1.0.',
      retryable: false,
      details: { sidebarRatio, middleRatio, rightRatio },
    };
    throw err;
  }

  const minTotalWidth =
    MIN_SIDEBAR_WIDTH +
    MIN_MIDDLE_WIDTH +
    MIN_RIGHT_PANEL_WIDTH +
    SPLITTER_TOTAL_WIDTH;
  const effectiveViewport = Math.max(Math.round(viewportWidth), minTotalWidth);
  const available = effectiveViewport - SPLITTER_TOTAL_WIDTH;

  let sidebarWidth = Math.max(
    MIN_SIDEBAR_WIDTH,
    Math.round(available * sidebarRatio),
  );
  let rightWidth = Math.max(
    MIN_RIGHT_PANEL_WIDTH,
    Math.round(available * rightRatio),
  );
  let middleWidth = Math.max(
    MIN_MIDDLE_WIDTH,
    available - sidebarWidth - rightWidth,
  );

  const excess = sidebarWidth + middleWidth + rightWidth - available;
  if (excess > 0) {
    const sidebarSlack = sidebarWidth - MIN_SIDEBAR_WIDTH;
    const middleSlack = middleWidth - MIN_MIDDLE_WIDTH;
    const rightSlack = rightWidth - MIN_RIGHT_PANEL_WIDTH;
    const totalSlack = sidebarSlack + middleSlack + rightSlack;

    if (totalSlack > 0) {
      sidebarWidth -= Math.min(
        sidebarSlack,
        Math.floor((excess * sidebarSlack) / totalSlack),
      );
      middleWidth -= Math.min(
        middleSlack,
        Math.floor((excess * middleSlack) / totalSlack),
      );
      rightWidth -= Math.min(
        rightSlack,
        Math.floor((excess * rightSlack) / totalSlack),
      );

      let remaining = sidebarWidth + middleWidth + rightWidth - available;
      while (remaining > 0) {
        if (middleWidth > MIN_MIDDLE_WIDTH && remaining > 0) {
          middleWidth -= 1;
          remaining -= 1;
        }
        if (rightWidth > MIN_RIGHT_PANEL_WIDTH && remaining > 0) {
          rightWidth -= 1;
          remaining -= 1;
        }
        if (sidebarWidth > MIN_SIDEBAR_WIDTH && remaining > 0) {
          sidebarWidth -= 1;
          remaining -= 1;
        }
      }
    }
  }

  return {
    sidebarWidth,
    middleWidth,
    rightWidth,
    splitterWidth: SPLITTER_TOTAL_WIDTH,
  };
}
