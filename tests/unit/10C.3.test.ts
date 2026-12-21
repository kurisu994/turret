import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { render } from 'svelte/server';
import { describe, expect, it } from 'vitest';
import type {
  AllowedActions,
  CommandError,
  FileChangeStatus,
  FileStatusEntry,
  RepoOperationKind,
  RepoSnapshot,
} from '$lib/ipc';
import type { KeyboardEventLike } from '$stores/focus.svelte';
import StatusBanner from '../../src/components/working-copy/StatusBanner.svelte';
import * as StatusBannerModule from '../../src/components/working-copy/StatusBanner.svelte';
import FileList from '../../src/components/working-copy/FileList.svelte';
import * as FileListModule from '../../src/components/working-copy/FileList.svelte';

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const REPO_ROOT = path.resolve(__dirname, '../..');

/**
 * 以兼容 tsc --noEmit（declare module '*.svelte' 仅声明 default）与 svelte-check 的方式
 * 安全读取 .svelte 组件 <script module lang="ts"> 导出的纯逻辑函数。
 */
function readModuleFunction<T>(mod: object, exportName: string): T {
  if (!(exportName in mod)) {
    throw new Error(`Expected module export "${exportName}" to exist`);
  }
  const candidate: unknown = Reflect.get(mod, exportName);
  if (typeof candidate !== 'function') {
    throw new Error(`Expected module export "${exportName}" to be a function`);
  }
  const widened: unknown = candidate;
  return widened as T;
}

// 与 StatusBanner.svelte <script module> 导出的返回结构保持 1:1 契约对齐
type OperationExitActionKind = 'continue' | 'skip' | 'abort';
type StatusBannerActionKind =
  | OperationExitActionKind
  | 'create_branch'
  | 'open_editor'
  | 'retry';

interface OperationButtonDescriptor {
  action: OperationExitActionKind;
  label: string;
  enabled: boolean;
  visible: boolean;
  disabledReason: string | null;
}

interface StatusBannerOperationContext {
  repoId: string | null;
  operationKind: RepoOperationKind;
  operationToken: string | null;
  stateVersion: number | null;
  indexVersion: number | null;
  headOid: string | null;
}

interface StatusBannerRetryTarget {
  action: StatusBannerActionKind;
  targetPath: string | null;
  errorCode: CommandError['code'];
  errorOperationId: string | null;
  retryable: boolean;
  repoId: string | null;
  operationKind: RepoOperationKind;
  operationToken: string | null;
  stateVersion: number | null;
  indexVersion: number | null;
  headOid: string | null;
}

interface StatusBannerRetryHandlers {
  onCreateBranchAtHead?: (headOid: string) => void | Promise<void>;
  onContinueOperation?: () => void | Promise<void>;
  onSkipOperation?: () => void | Promise<void>;
  onAbortOperation?: () => void | Promise<void>;
  onOpenInEditor?: (repoPath: string) => void | Promise<void>;
  onRetryError?: (error: CommandError) => void | Promise<void>;
}

interface StatusBannerRetryEligibility {
  allowed: boolean;
  reason: string | null;
}

interface StatusBannerHandlerAvailability {
  canCreateBranchAtHead?: boolean;
  canContinueOperation?: boolean;
  canSkipOperation?: boolean;
  canAbortOperation?: boolean;
  canOpenInEditor?: boolean;
  canRetryError?: boolean;
}

interface StatusBannerExecuteOptions {
  targetPath?: string | null;
  repoId?: string | null;
  operationKind?: RepoOperationKind;
  operationToken?: string | null;
  stateVersion?: number | null;
  indexVersion?: number | null;
  headOid?: string | null;
  context?: StatusBannerOperationContext | null;
}

interface StatusBannerModel {
  unborn: {
    visible: true;
    branchLabel: string;
    headline: string;
    description: string;
  } | null;
  detached: {
    visible: true;
    shortOid: string | null;
    fullOid: string | null;
    headline: string;
    description: string;
    canCreateBranch: boolean;
    createBranchDisabledReason: string | null;
  } | null;
  operation: {
    visible: true;
    kind: Exclude<RepoOperationKind, 'None'>;
    title: string;
    progressText: string | null;
    step: number | null;
    total: number | null;
    conflictCount: number;
    conflictedPaths: string[];
    hasConflicts: boolean;
    canOpenInEditor: boolean;
    openEditorDisabledReason: string | null;
    buttons: OperationButtonDescriptor[];
  } | null;
  conflicts: {
    visible: true;
    title: string;
    description: string;
    conflictCount: number;
    conflictedPaths: string[];
    canOpenInEditor: boolean;
    openEditorDisabledReason: string | null;
  } | null;
  error: {
    code: CommandError['code'];
    message: string;
    retryable: boolean;
    canRetry: boolean;
    retryDisabledReason: string | null;
    operationId: string | null;
    latestStateVersion: number | null;
    latestIndexVersion: number | null;
    guidance: string;
  } | null;
  hasVisibleBanner: boolean;
  primaryTone: 'info' | 'warning' | 'danger' | null;
}

interface StatusBannerActionState {
  generation: number;
  repoId: string | null;
  pendingAction: StatusBannerActionKind | null;
  pendingTargetPath: string | null;
  actionError: CommandError | null;
  lastFailedAction: StatusBannerActionKind | null;
  lastFailedTargetPath: string | null;
  lastFailedContext: StatusBannerRetryTarget | null;
  optimisticSuccessDisplayed: false;
}

interface StatusBannerActionResult {
  ok: boolean;
  skipped: boolean;
  stale: boolean;
  error: CommandError | null;
}

interface StatusBannerActionCoordinator {
  getState(): StatusBannerActionState;
  getGeneration(): number;
  getRepoId(): string | null;
  setRepoId(repoId: string | null): number;
  syncContext(context: StatusBannerOperationContext | null): void;
  execute(
    action: StatusBannerActionKind,
    runner: () => void | Promise<void>,
    targetPathOrOptions?: string | null | StatusBannerExecuteOptions,
  ): Promise<StatusBannerActionResult>;
  retry(
    snapshot: RepoSnapshot | null,
    handlers: StatusBannerRetryHandlers,
    options?: {
      context?: StatusBannerOperationContext | null;
      isBusy?: boolean;
    },
  ): Promise<StatusBannerActionResult>;
  clearError(): void;
  reset(nextRepoId?: string | null): void;
}

// 与 FileList.svelte <script module> 导出的返回结构保持 1:1 契约对齐
type FileListViewMode = 'tree' | 'flat';
type FileCheckboxState = 'checked' | 'indeterminate' | 'unchecked';
type FileToggleIntent = 'stage' | 'unstage';

interface StatusBadgeInfo {
  status: FileChangeStatus;
  code: string;
  label: string;
  tone:
    | 'neutral'
    | 'added'
    | 'modified'
    | 'deleted'
    | 'renamed'
    | 'untracked'
    | 'conflicted';
}

interface FileDisplayLabel {
  primary: string;
  directory: string;
  renameFrom: string | null;
  fullDisplay: string;
}

interface FileTreeDirNode {
  kind: 'dir';
  id: string;
  name: string;
  dirPath: string;
  depth: number;
  children: FileTreeNode[];
  fileCount: number;
  conflictCount: number;
}

interface FileTreeFileNode {
  kind: 'file';
  id: string;
  name: string;
  dirPath: string;
  depth: number;
  entry: FileStatusEntry;
}

type FileTreeNode = FileTreeDirNode | FileTreeFileNode;

type FileListVisibleRow =
  | {
      kind: 'dir';
      id: string;
      dirPath: string;
      name: string;
      depth: number;
      parentId: string | null;
      expanded: boolean;
      fileCount: number;
      conflictCount: number;
    }
  | {
      kind: 'file';
      id: string;
      repoPath: string;
      displayPath: string;
      name: string;
      dirPath: string;
      depth: number;
      parentId: string | null;
      entry: FileStatusEntry;
      checkboxState: FileCheckboxState;
    };

interface ScrollAnchorSnapshot {
  anchorRowId: string | null;
  offsetWithinRow: number;
  scrollTop: number;
  anchorIndex: number;
}

type FileListKeyAction =
  | { type: 'select'; rowId: string; repoPath: string | null }
  | { type: 'toggle_stage'; entry: FileStatusEntry; intent: FileToggleIntent }
  | { type: 'expand_dir'; dirPath: string }
  | { type: 'collapse_dir'; dirPath: string }
  | { type: 'toggle_dir'; dirPath: string }
  | { type: 'none' };

type FileListBulkActionKind = 'stage_all' | 'unstage_all';

type FileStageToggleDisableReason =
  | 'no_repo'
  | 'busy'
  | 'in_flight'
  | 'no_selection'
  | 'cannot_stage'
  | 'cannot_unstage'
  | 'no_handler'
  | 'empty_path';

interface FileStageToggleEligibilityInput {
  entry: FileStatusEntry;
  hasRepo: boolean;
  allowedActions?: AllowedActions;
  isBusy?: boolean;
  isPending?: boolean;
  hasHandler?: boolean;
  requireSelected?: boolean;
  selectedPath?: string | null;
}

interface FileStageToggleEligibility {
  allowed: boolean;
  intent: FileToggleIntent;
  reason: FileStageToggleDisableReason | null;
}

interface ResolveFileListKeyActionOptions {
  selectedPath?: string | null;
  hasRepo?: boolean;
  allowedActions?: AllowedActions;
  isBusy?: boolean;
  isPending?: boolean | ((repoPath: string) => boolean);
  hasStageHandler?: boolean;
  hasUnstageHandler?: boolean;
}

interface FileListToggleActionOptions {
  repoId?: string | null;
  hasRepo?: boolean;
  allowedActions?: AllowedActions;
  isBusy?: boolean;
  requireSelected?: boolean;
  selectedPath?: string | null;
}

interface FileListBulkActionOptions {
  repoId?: string | null;
  hasRepo?: boolean;
  isBusy?: boolean;
}

interface FileListActionState {
  generation: number;
  repoId: string | null;
  pendingPaths: readonly string[];
  pendingBulkAction: FileListBulkActionKind | null;
  lastActionError: CommandError | null;
  optimisticCheckboxMutated: false;
}

interface FileListActionResult {
  ok: boolean;
  skipped: boolean;
  stale: boolean;
  intent: FileToggleIntent | FileListBulkActionKind;
  paths: string[];
  error: CommandError | null;
}

interface FileListActionCoordinator {
  getState(): FileListActionState;
  getGeneration(): number;
  getRepoId(): string | null;
  setRepoId(repoId: string | null): number;
  isPathPending(repoPath: string): boolean;
  runStageToggle(
    entry: FileStatusEntry,
    handlers: {
      onStagePaths?: (paths: string[]) => void | Promise<void>;
      onUnstagePaths?: (paths: string[]) => void | Promise<void>;
    },
    options?: FileListToggleActionOptions,
  ): Promise<FileListActionResult>;
  runStageAll(
    files: readonly FileStatusEntry[],
    allowedActions: AllowedActions | undefined,
    onStageAll: ((paths: string[]) => void | Promise<void>) | undefined,
    options?: FileListBulkActionOptions,
  ): Promise<FileListActionResult>;
  runUnstageAll(
    files: readonly FileStatusEntry[],
    allowedActions: AllowedActions | undefined,
    onUnstageAll: ((paths: string[]) => void | Promise<void>) | undefined,
    options?: FileListBulkActionOptions,
  ): Promise<FileListActionResult>;
  clearError(): void;
  reset(nextRepoId?: string | null): void;
}

// 读取 StatusBanner.svelte <script module> 导出的真实纯函数
const formatShortOid = readModuleFunction<
  (oid: string | null, length?: number) => string | null
>(StatusBannerModule, 'formatShortOid');
const formatOperationProgress = readModuleFunction<
  (step: number | null, total: number | null) => string | null
>(StatusBannerModule, 'formatOperationProgress');
const buildOperationContextFromSnapshot = readModuleFunction<
  (snapshot: RepoSnapshot | null, operationToken?: string | null) => StatusBannerOperationContext
>(StatusBannerModule, 'buildOperationContextFromSnapshot');
const isRetryTargetMatchingContext = readModuleFunction<
  (
    target: StatusBannerRetryTarget | null,
    current: StatusBannerOperationContext | null,
  ) => boolean
>(StatusBannerModule, 'isRetryTargetMatchingContext');
const evaluateRetryTargetEligibility = readModuleFunction<
  (
    target: StatusBannerRetryTarget | null,
    snapshot: RepoSnapshot | null,
    currentContext: StatusBannerOperationContext | null,
    isBusy?: boolean,
    handlers?: StatusBannerRetryHandlers,
  ) => StatusBannerRetryEligibility
>(StatusBannerModule, 'evaluateRetryTargetEligibility');
const getAllowedOperationButtons = readModuleFunction<
  (
    snapshot: RepoSnapshot | null,
    isBusy?: boolean,
    handlers?: Pick<
      StatusBannerHandlerAvailability,
      'canContinueOperation' | 'canSkipOperation' | 'canAbortOperation'
    >,
  ) => OperationButtonDescriptor[]
>(StatusBannerModule, 'getAllowedOperationButtons');
const buildStatusBannerModel = readModuleFunction<
  (
    snapshot: RepoSnapshot | null,
    lastError: CommandError | null,
    isBusy?: boolean,
    handlers?: StatusBannerHandlerAvailability,
  ) => StatusBannerModel
>(StatusBannerModule, 'buildStatusBannerModel');
const createStatusBannerActionCoordinator = readModuleFunction<
  (onStateChange?: (state: StatusBannerActionState) => void) => StatusBannerActionCoordinator
>(StatusBannerModule, 'createStatusBannerActionCoordinator');

// 读取 FileList.svelte <script module> 导出的真实纯函数
const computeCheckboxState = readModuleFunction<
  (entry: FileStatusEntry) => FileCheckboxState
>(FileListModule, 'computeCheckboxState');
const resolveSpaceToggleAction = readModuleFunction<
  (entry: FileStatusEntry) => FileToggleIntent
>(FileListModule, 'resolveSpaceToggleAction');
const resolveUnstagePathsForEntry = readModuleFunction<
  (entry: FileStatusEntry) => string[]
>(FileListModule, 'resolveUnstagePathsForEntry');
const resolveToggleTargetPaths = readModuleFunction<
  (entry: FileStatusEntry, intent?: FileToggleIntent) => string[]
>(FileListModule, 'resolveToggleTargetPaths');
const evaluateFileStageToggleEligibility = readModuleFunction<
  (input: FileStageToggleEligibilityInput) => FileStageToggleEligibility
>(FileListModule, 'evaluateFileStageToggleEligibility');
const getFileChangeStatusBadge = readModuleFunction<
  (status: FileChangeStatus) => StatusBadgeInfo
>(FileListModule, 'getFileChangeStatusBadge');
const formatFileDisplayLabel = readModuleFunction<
  (entry: FileStatusEntry) => FileDisplayLabel
>(FileListModule, 'formatFileDisplayLabel');
const buildFileTree = readModuleFunction<
  (files: readonly FileStatusEntry[]) => FileTreeNode[]
>(FileListModule, 'buildFileTree');
const flattenVisibleFileItems = readModuleFunction<
  (
    files: readonly FileStatusEntry[],
    viewMode: FileListViewMode,
    collapsedDirs?: ReadonlySet<string> | readonly string[],
  ) => FileListVisibleRow[]
>(FileListModule, 'flattenVisibleFileItems');
const resolveNextSelectionAfterSnapshot = readModuleFunction<
  (
    prevFiles: readonly FileStatusEntry[],
    nextFiles: readonly FileStatusEntry[],
    prevSelectedPath: string | null,
  ) => string | null
>(FileListModule, 'resolveNextSelectionAfterSnapshot');
const captureScrollAnchor = readModuleFunction<
  (
    rows: readonly FileListVisibleRow[],
    scrollTop: number,
    rowHeight: number,
  ) => ScrollAnchorSnapshot
>(FileListModule, 'captureScrollAnchor');
const restoreScrollTopAfterSnapshot = readModuleFunction<
  (
    nextRows: readonly FileListVisibleRow[],
    anchor: ScrollAnchorSnapshot,
    rowHeight: number,
    viewportHeight?: number,
  ) => number
>(FileListModule, 'restoreScrollTopAfterSnapshot');
const resolveFileListKeyAction = readModuleFunction<
  (
    rows: readonly FileListVisibleRow[],
    currentRowId: string | null,
    event: KeyboardEventLike,
    options?: ResolveFileListKeyActionOptions,
  ) => FileListKeyAction
>(FileListModule, 'resolveFileListKeyAction');
const getStageablePaths = readModuleFunction<
  (files: readonly FileStatusEntry[]) => string[]
>(FileListModule, 'getStageablePaths');
const getUnstageablePaths = readModuleFunction<
  (files: readonly FileStatusEntry[]) => string[]
>(FileListModule, 'getUnstageablePaths');
const createFileListActionCoordinator = readModuleFunction<
  (onStateChange?: (state: FileListActionState) => void) => FileListActionCoordinator
>(FileListModule, 'createFileListActionCoordinator');

function makeFileEntry(
  repoPath: string,
  overrides: Partial<FileStatusEntry> = {},
): FileStatusEntry {
  return {
    repoPath,
    displayPath: overrides.displayPath ?? repoPath,
    indexStatus: overrides.indexStatus ?? 'Unmodified',
    worktreeStatus: overrides.worktreeStatus ?? 'Modified',
    oldPath: overrides.oldPath ?? null,
    isConflicted: overrides.isConflicted ?? false,
  };
}

function makeSnapshot(overrides: Partial<RepoSnapshot> = {}): RepoSnapshot {
  const defaultAllowed: AllowedActions = {
    hasStagedChanges: false,
    canCommit: false,
    canStage: true,
    canUnstage: false,
    canContinueOperation: false,
    canSkipOperation: false,
    canAbortOperation: false,
    canCreateBranchAtHead: true,
  };

  return {
    repoId: 'repo-10c3',
    worktreePath: '/tmp/turret-10c3',
    gitDirPath: '/tmp/turret-10c3/.git',
    stateVersion: 1,
    indexVersion: 1,
    headKind: 'Normal',
    headBranch: 'main',
    headOid: 'a1b2c3d4e5f60718293a4b5c6d7e8f9012345678',
    operationKind: 'None',
    operationStep: null,
    operationTotal: null,
    conflictCount: 0,
    conflictedPaths: [],
    files: [],
    ...overrides,
    allowedActions: {
      ...defaultAllowed,
      ...(overrides.allowedActions ?? {}),
    },
  };
}

describe('10C.3 StatusBanner：Unborn / Detached / Merge / Rebase / CherryPick / Revert 与错误反馈（a02 / a03）', () => {
  it('Normal 且无错误时不渲染异常横幅，Unborn HEAD（headOid === null）安全渲染且绝不崩溃', () => {
    const normalSnapshot = makeSnapshot();
    const normalModel = buildStatusBannerModel(normalSnapshot, null);
    expect(normalModel.hasVisibleBanner).toBe(false);
    expect(normalModel.unborn).toBeNull();
    expect(normalModel.detached).toBeNull();
    expect(normalModel.operation).toBeNull();
    expect(normalModel.error).toBeNull();

    const normalRender = render(StatusBanner, {
      props: { snapshot: normalSnapshot, lastError: null },
    });
    expect(normalRender.body).not.toContain('data-testid="working-copy-status-banner"');

    // Unborn HEAD：headOid 为 null，允许空仓首提，禁止原地建分支
    expect(formatShortOid(null)).toBeNull();
    expect(formatShortOid('   ')).toBeNull();
    expect(formatShortOid('abcdef1234567890')).toBe('abcdef1');

    const unbornSnapshot = makeSnapshot({
      headKind: 'Unborn',
      headBranch: 'main',
      headOid: null,
      allowedActions: {
        hasStagedChanges: true,
        canCommit: true,
        canStage: false,
        canUnstage: true,
        canContinueOperation: false,
        canSkipOperation: false,
        canAbortOperation: false,
        canCreateBranchAtHead: false,
      },
    });
    const unbornModel = buildStatusBannerModel(unbornSnapshot, null);
    expect(unbornModel.hasVisibleBanner).toBe(true);
    expect(unbornModel.primaryTone).toBe('info');
    expect(unbornModel.unborn?.branchLabel).toBe('main');
    expect(unbornModel.detached).toBeNull();
    expect(unbornModel.operation).toBeNull();

    const unbornRender = render(StatusBanner, {
      props: { snapshot: unbornSnapshot },
    });
    expect(unbornRender.body).toContain('data-testid="status-banner-unborn"');
    expect(unbornRender.body).toContain('Unborn HEAD');
    expect(unbornRender.body).toContain('main');
    expect(unbornRender.body).not.toContain('data-testid="status-banner-detached"');
  });

  it('Detached HEAD 常驻展示短 OID 与「在此创建分支」按钮，并严格受 allowedActions.canCreateBranchAtHead 门控', () => {
    const detachedSnapshot = makeSnapshot({
      headKind: 'Detached',
      headBranch: null,
      headOid: 'deadbeef0123456789abcdef0123456789abcdef',
      allowedActions: {
        hasStagedChanges: false,
        canCommit: false,
        canStage: false,
        canUnstage: false,
        canContinueOperation: false,
        canSkipOperation: false,
        canAbortOperation: false,
        canCreateBranchAtHead: true,
      },
    });

    const model = buildStatusBannerModel(detachedSnapshot, null);
    expect(model.detached).not.toBeNull();
    expect(model.detached?.shortOid).toBe('deadbee');
    expect(model.detached?.canCreateBranch).toBe(true);
    expect(model.primaryTone).toBe('warning');

    const enabledRender = render(StatusBanner, {
      props: {
        snapshot: detachedSnapshot,
        onCreateBranchAtHead: () => {},
      },
    });
    expect(enabledRender.body).toContain('data-testid="status-banner-detached"');
    expect(enabledRender.body).toContain('deadbee');
    expect(enabledRender.body).toContain('data-testid="status-banner-create-branch"');
    expect(enabledRender.body).toContain('在此创建分支');
    expect(enabledRender.body).not.toMatch(
      /data-testid="status-banner-create-branch"[^>]*disabled/,
    );

    // 未绑定创建分支处理器时，按钮必须禁用并提示禁用原因（P2-09）
    const missingHandlerRender = render(StatusBanner, {
      props: { snapshot: detachedSnapshot },
    });
    expect(missingHandlerRender.body).toMatch(
      /data-testid="status-banner-create-branch"[^>]*disabled/,
    );
    expect(missingHandlerRender.body).toMatch(
      /data-testid="status-banner-create-branch"[^>]*aria-disabled="true"/,
    );

    // 当后端不允许 canCreateBranchAtHead 时按钮必须禁用
    const disabledSnapshot = makeSnapshot({
      headKind: 'Detached',
      headBranch: null,
      headOid: 'deadbeef0123456789abcdef0123456789abcdef',
      allowedActions: {
        hasStagedChanges: false,
        canCommit: false,
        canStage: false,
        canUnstage: false,
        canContinueOperation: false,
        canSkipOperation: false,
        canAbortOperation: false,
        canCreateBranchAtHead: false,
      },
    });
    const disabledModel = buildStatusBannerModel(disabledSnapshot, null);
    expect(disabledModel.detached?.canCreateBranch).toBe(false);

    const disabledRender = render(StatusBanner, {
      props: { snapshot: disabledSnapshot },
    });
    expect(disabledRender.body).toMatch(
      /data-testid="status-banner-create-branch"[^>]*aria-disabled="true"/,
    );
  });

  it('Merging 冲突态与已解决态：展示冲突列表与外部编辑器出口，且无论如何绝不展示或启用 Skip', () => {
    const mergeConflictSnapshot = makeSnapshot({
      operationKind: 'Merging',
      conflictCount: 2,
      conflictedPaths: ['src/auth.ts', 'src/config.ts'],
      allowedActions: {
        hasStagedChanges: false,
        canCommit: false,
        canStage: true,
        canUnstage: false,
        canContinueOperation: false,
        // 即便异常输入错误地传入 true，Merging 硬门禁仍绝不展示或启用 Skip
        canSkipOperation: true,
        canAbortOperation: true,
        canCreateBranchAtHead: true,
      },
    });

    const buttonsConflict = getAllowedOperationButtons(mergeConflictSnapshot);
    expect(buttonsConflict.map((b) => b.action)).toEqual(['continue', 'abort']);
    expect(buttonsConflict.find((b) => b.action === 'skip')).toBeUndefined();
    expect(buttonsConflict.find((b) => b.action === 'continue')?.enabled).toBe(false);
    expect(buttonsConflict.find((b) => b.action === 'abort')?.enabled).toBe(true);

    const mergeConflictRender = render(StatusBanner, {
      props: { snapshot: mergeConflictSnapshot },
    });
    expect(mergeConflictRender.body).toContain('data-operation-kind="Merging"');
    expect(mergeConflictRender.body).toContain('2 个冲突文件');
    expect(mergeConflictRender.body).toContain('data-conflict-path="src/auth.ts"');
    expect(mergeConflictRender.body).toContain('data-conflict-path="src/config.ts"');
    expect(mergeConflictRender.body).toContain('data-editor-path="src/auth.ts"');
    expect(mergeConflictRender.body).toContain('data-editor-path="src/config.ts"');
    expect(mergeConflictRender.body).toContain('data-testid="status-banner-action-continue"');
    expect(mergeConflictRender.body).toContain('data-testid="status-banner-action-abort"');
    expect(mergeConflictRender.body).not.toContain('data-testid="status-banner-action-skip"');

    // Merge 冲突全部解决后：Continue 恢复启用，Abort 启用，Skip 依然绝不存在
    const mergeResolvedSnapshot = makeSnapshot({
      operationKind: 'Merging',
      conflictCount: 0,
      conflictedPaths: [],
      allowedActions: {
        hasStagedChanges: true,
        canCommit: true,
        canStage: false,
        canUnstage: true,
        canContinueOperation: true,
        canSkipOperation: false,
        canAbortOperation: true,
        canCreateBranchAtHead: true,
      },
    });

    const buttonsResolved = getAllowedOperationButtons(mergeResolvedSnapshot);
    expect(buttonsResolved.map((b) => b.action)).toEqual(['continue', 'abort']);
    expect(buttonsResolved.find((b) => b.action === 'continue')?.enabled).toBe(true);
    expect(buttonsResolved.find((b) => b.action === 'abort')?.enabled).toBe(true);
    expect(buttonsResolved.find((b) => b.action === 'skip')).toBeUndefined();

    const mergeResolvedRender = render(StatusBanner, {
      props: { snapshot: mergeResolvedSnapshot },
    });
    expect(mergeResolvedRender.body).toContain('冲突已全部解决');
    expect(mergeResolvedRender.body).not.toContain('data-testid="status-banner-action-skip"');
  });

  it('Rebasing / CherryPicking / Reverting：展示进度、组合态 Detached、冲突兜底与合法 Continue/Skip/Abort 门控', () => {
    expect(formatOperationProgress(2, 5)).toBe('第 2 / 5 步');
    expect(formatOperationProgress(3, null)).toBe('第 3 步');
    expect(formatOperationProgress(null, null)).toBeNull();

    // 1. Rebasing + Detached HEAD 组合态
    const rebaseSnapshot = makeSnapshot({
      headKind: 'Detached',
      headBranch: null,
      headOid: '1234567890abcdef1234567890abcdef12345678',
      operationKind: 'Rebasing',
      operationStep: 2,
      operationTotal: 5,
      conflictCount: 1,
      conflictedPaths: ['src/core/rebase.ts'],
      allowedActions: {
        hasStagedChanges: false,
        canCommit: false,
        canStage: true,
        canUnstage: false,
        canContinueOperation: false,
        canSkipOperation: true,
        canAbortOperation: true,
        canCreateBranchAtHead: true,
      },
    });
    const rebaseModel = buildStatusBannerModel(rebaseSnapshot, null);
    expect(rebaseModel.detached?.shortOid).toBe('1234567');
    expect(rebaseModel.operation?.progressText).toBe('第 2 / 5 步');
    expect(rebaseModel.operation?.buttons.map((b) => b.action)).toEqual([
      'continue',
      'skip',
      'abort',
    ]);
    expect(rebaseModel.operation?.buttons.find((b) => b.action === 'continue')?.enabled).toBe(
      false,
    );
    expect(rebaseModel.operation?.buttons.find((b) => b.action === 'skip')?.enabled).toBe(true);
    expect(rebaseModel.operation?.buttons.find((b) => b.action === 'abort')?.enabled).toBe(true);

    const rebaseRender = render(StatusBanner, {
      props: { snapshot: rebaseSnapshot },
    });
    expect(rebaseRender.body).toContain('data-testid="status-banner-detached"');
    expect(rebaseRender.body).toContain('data-operation-kind="Rebasing"');
    expect(rebaseRender.body).toContain('第 2 / 5 步');
    expect(rebaseRender.body).toContain('data-testid="status-banner-action-skip"');

    // 2. CherryPicking：验证当 conflictedPaths 为空但 files 含冲突条目时仍能兜底提取冲突路径
    const cherryPickSnapshot = makeSnapshot({
      operationKind: 'CherryPicking',
      operationStep: 1,
      operationTotal: 3,
      conflictCount: 1,
      conflictedPaths: [],
      files: [
        makeFileEntry('src/pick.ts', {
          indexStatus: 'Conflicted',
          worktreeStatus: 'Conflicted',
          isConflicted: true,
        }),
      ],
      allowedActions: {
        hasStagedChanges: false,
        canCommit: false,
        canStage: true,
        canUnstage: false,
        canContinueOperation: false,
        canSkipOperation: true,
        canAbortOperation: true,
        canCreateBranchAtHead: true,
      },
    });
    const cherryModel = buildStatusBannerModel(cherryPickSnapshot, null);
    expect(cherryModel.operation?.conflictedPaths).toEqual(['src/pick.ts']);
    expect(cherryModel.operation?.buttons.map((b) => b.action)).toEqual([
      'continue',
      'skip',
      'abort',
    ]);

    // 3. Reverting 已解决态：Continue / Skip / Abort 全部合法启用
    const revertResolvedSnapshot = makeSnapshot({
      operationKind: 'Reverting',
      operationStep: 1,
      operationTotal: 1,
      conflictCount: 0,
      conflictedPaths: [],
      allowedActions: {
        hasStagedChanges: true,
        canCommit: true,
        canStage: false,
        canUnstage: true,
        canContinueOperation: true,
        canSkipOperation: true,
        canAbortOperation: true,
        canCreateBranchAtHead: true,
      },
    });
    const revertButtons = getAllowedOperationButtons(revertResolvedSnapshot);
    expect(revertButtons.every((b) => b.enabled)).toBe(true);
    expect(revertButtons.map((b) => b.action)).toEqual(['continue', 'skip', 'abort']);

    const revertRender = render(StatusBanner, {
      props: { snapshot: revertResolvedSnapshot },
    });
    expect(revertRender.body).toContain('data-operation-kind="Reverting"');
    expect(revertRender.body).toContain('第 1 / 1 步');
  });

  it('错误展示区与异步动作协调器：展示错误码/重试按钮，失败立即回滚 pending 态且绝不显示假成功，编辑器回调精准透传路径', async () => {
    const lockError: CommandError = {
      code: 'ExternalLock',
      message: 'Another git process holds .git/index.lock',
      retryable: true,
      details: { lockFile: '.git/index.lock' },
      operationId: 'op-lock-1',
      latestStateVersion: 7,
      latestIndexVersion: 4,
    };

    const retryableRender = render(StatusBanner, {
      props: {
        snapshot: makeSnapshot(),
        lastError: lockError,
      },
    });
    expect(retryableRender.body).toContain('data-testid="status-banner-error"');
    expect(retryableRender.body).toContain('ExternalLock');
    expect(retryableRender.body).toContain('state v7');
    expect(retryableRender.body).toContain('data-testid="status-banner-error-retry"');
    // 未绑定 onRetryError 时，外部错误的重试按钮禁用（P2-09）
    expect(retryableRender.body).toMatch(
      /data-testid="status-banner-error-retry"[^>]*aria-disabled="true"/,
    );

    const retryableWithHandlerRender = render(StatusBanner, {
      props: {
        snapshot: makeSnapshot(),
        lastError: lockError,
        onRetryError: () => {},
      },
    });
    expect(retryableWithHandlerRender.body).not.toMatch(
      /data-testid="status-banner-error-retry"[^>]*\bdisabled\b/,
    );

    const nonRetryableError: CommandError = {
      code: 'InvalidInput',
      message: 'Merge operation does not support skip',
      retryable: false,
      details: null,
    };
    const nonRetryableRender = render(StatusBanner, {
      props: {
        snapshot: makeSnapshot(),
        lastError: nonRetryableError,
      },
    });
    expect(nonRetryableRender.body).toContain('InvalidInput');
    expect(nonRetryableRender.body).not.toContain('data-testid="status-banner-error-retry"');

    // 验证异步动作协调器：pending 互斥 + 失败不显示假成功 + 外部编辑器路径回调
    const observedStates: StatusBannerActionState[] = [];
    const coordinator = createStatusBannerActionCoordinator((next) => {
      observedStates.push(next);
    });

    let rejectContinue: ((reason?: unknown) => void) | undefined;
    const pendingPromise = coordinator.execute('continue', () => {
      return new Promise<void>((_resolve, reject) => {
        rejectContinue = reject;
      });
    });

    expect(coordinator.getState().pendingAction).toBe('continue');
    expect(coordinator.getState().optimisticSuccessDisplayed).toBe(false);

    // 并发重入应被拦截跳过
    const reentrant = await coordinator.execute('abort', () => {});
    expect(reentrant.skipped).toBe(true);
    expect(reentrant.ok).toBe(false);

    rejectContinue?.(lockError);
    const failedResult = await pendingPromise;
    expect(failedResult.ok).toBe(false);
    expect(failedResult.skipped).toBe(false);
    expect(failedResult.error?.code).toBe('ExternalLock');

    const afterFailure = coordinator.getState();
    expect(afterFailure.pendingAction).toBeNull();
    expect(afterFailure.actionError?.code).toBe('ExternalLock');
    expect(afterFailure.lastFailedAction).toBe('continue');
    expect(afterFailure.optimisticSuccessDisplayed).toBe(false);
    expect(observedStates.every((s) => s.optimisticSuccessDisplayed === false)).toBe(true);

    // 外部编辑器回调测试
    const openedPaths: string[] = [];
    const editorRes = await coordinator.execute(
      'open_editor',
      async () => {
        openedPaths.push('src/conflict/file.ts');
      },
      'src/conflict/file.ts',
    );
    expect(editorRes.ok).toBe(true);
    expect(openedPaths).toEqual(['src/conflict/file.ts']);
    expect(coordinator.getState().actionError).toBeNull();
    expect(coordinator.getState().pendingAction).toBeNull();
  });

  it('P2-08：operationKind === None 但存在冲突（如 stash apply 冲突）时展示独立冲突横幅与编辑器入口，且绝不渲染 Continue/Skip/Abort', () => {
    const stashConflictSnapshot = makeSnapshot({
      operationKind: 'None',
      conflictCount: 2,
      conflictedPaths: ['src/stash-a.ts', 'src/stash-b.ts'],
      allowedActions: {
        hasStagedChanges: false,
        canCommit: false,
        canStage: true,
        canUnstage: false,
        canContinueOperation: false,
        canSkipOperation: false,
        canAbortOperation: false,
        canCreateBranchAtHead: true,
      },
    });

    const model = buildStatusBannerModel(stashConflictSnapshot, null);
    expect(model.hasVisibleBanner).toBe(true);
    expect(model.primaryTone).toBe('danger');
    expect(model.operation).toBeNull();
    expect(model.conflicts).not.toBeNull();
    expect(model.conflicts?.conflictCount).toBe(2);
    expect(model.conflicts?.conflictedPaths).toEqual([
      'src/stash-a.ts',
      'src/stash-b.ts',
    ]);

    // 当 conflictedPaths 为空但 files 中含冲突项时仍能兜底提取冲突路径
    const fallbackFilesSnapshot = makeSnapshot({
      operationKind: 'None',
      conflictCount: 1,
      conflictedPaths: [],
      files: [
        makeFileEntry('src/stash-fallback.ts', {
          indexStatus: 'Conflicted',
          worktreeStatus: 'Conflicted',
          isConflicted: true,
        }),
      ],
    });
    const fallbackModel = buildStatusBannerModel(fallbackFilesSnapshot, null);
    expect(fallbackModel.hasVisibleBanner).toBe(true);
    expect(fallbackModel.conflicts?.conflictedPaths).toEqual(['src/stash-fallback.ts']);
    expect(fallbackModel.operation).toBeNull();

    // SSR 渲染：包含冲突横幅与编辑器按钮，绝无任何 Continue / Skip / Abort 按钮
    const withEditorRender = render(StatusBanner, {
      props: {
        snapshot: stashConflictSnapshot,
        onOpenInEditor: () => {},
      },
    });
    expect(withEditorRender.body).toContain('data-testid="working-copy-status-banner"');
    expect(withEditorRender.body).toContain('data-testid="status-banner-conflicts"');
    expect(withEditorRender.body).toContain('2 个冲突文件');
    expect(withEditorRender.body).toContain('data-conflict-path="src/stash-a.ts"');
    expect(withEditorRender.body).toContain('data-editor-path="src/stash-a.ts"');
    expect(withEditorRender.body).not.toContain('data-testid="status-banner-operation"');
    expect(withEditorRender.body).not.toContain('data-testid="status-banner-action-continue"');
    expect(withEditorRender.body).not.toContain('data-testid="status-banner-action-skip"');
    expect(withEditorRender.body).not.toContain('data-testid="status-banner-action-abort"');
    expect(withEditorRender.body).not.toMatch(
      /data-testid="status-banner-open-editor"[^>]*disabled/,
    );

    // 未绑定 onOpenInEditor 时，编辑器按钮应禁用并提示原因（P2-09）
    const withoutEditorRender = render(StatusBanner, {
      props: { snapshot: stashConflictSnapshot },
    });
    expect(withoutEditorRender.body).toMatch(
      /data-testid="status-banner-open-editor"[^>]*aria-disabled="true"/,
    );
  });

  it('P1-13：StatusBanner 跨仓切换与 reset 递增代际，旧仓迟到失败/成功绝不清理新仓 pending 或覆盖新仓错误', async () => {
    const coordinator = createStatusBannerActionCoordinator();
    const initialGen = coordinator.getGeneration();

    const genA = coordinator.setRepoId('repo-a');
    expect(genA).toBeGreaterThan(initialGen);

    let rejectRepoA!: (reason?: unknown) => void;
    const promiseA = coordinator.execute(
      'abort',
      () =>
        new Promise<void>((_resolve, reject) => {
          rejectRepoA = reject;
        }),
      { repoId: 'repo-a', operationKind: 'Rebasing', stateVersion: 1 },
    );
    expect(coordinator.getState().pendingAction).toBe('abort');
    expect(coordinator.getState().repoId).toBe('repo-a');

    // 切到 B 仓：代际递增、清空旧仓 pending，并启动 B 仓 Continue
    const genB = coordinator.setRepoId('repo-b');
    expect(genB).toBeGreaterThan(genA);
    expect(coordinator.getState().pendingAction).toBeNull();

    // 已绑定 B 仓后，携带旧仓 repo-a 的新调用应被直接拒绝
    const staleCall = await coordinator.execute('abort', async () => {}, {
      repoId: 'repo-a',
    });
    expect(staleCall.skipped).toBe(true);
    expect(staleCall.stale).toBe(true);

    let resolveRepoB!: () => void;
    const promiseB = coordinator.execute(
      'continue',
      () =>
        new Promise<void>((resolve) => {
          resolveRepoB = resolve;
        }),
      { repoId: 'repo-b', operationKind: 'Merging', stateVersion: 3 },
    );
    expect(coordinator.getState().pendingAction).toBe('continue');

    // A 仓请求迟到失败：不得清空 B 仓 pendingAction，也不得将 A 仓错误写入 B 仓
    const repoAError: CommandError = {
      code: 'ExternalLock',
      message: 'repo-a index.lock timeout',
      retryable: true,
      details: null,
    };
    rejectRepoA(repoAError);
    const resultA = await promiseA;
    expect(resultA.stale).toBe(true);
    expect(resultA.ok).toBe(false);
    expect(coordinator.getState().repoId).toBe('repo-b');
    expect(coordinator.getState().generation).toBe(genB);
    expect(coordinator.getState().pendingAction).toBe('continue');
    expect(coordinator.getState().actionError).toBeNull();
    expect(coordinator.getState().lastFailedContext).toBeNull();

    // B 仓正常完成
    resolveRepoB();
    const resultB = await promiseB;
    expect(resultB.ok).toBe(true);
    expect(resultB.stale).toBe(false);
    expect(coordinator.getState().pendingAction).toBeNull();

    // 同仓 reset() 后旧请求迟到成功也不得清理新请求 pending
    let resolveOld!: () => void;
    const oldPromise = coordinator.execute(
      'skip',
      () =>
        new Promise<void>((resolve) => {
          resolveOld = resolve;
        }),
    );
    const genBeforeReset = coordinator.getGeneration();
    coordinator.reset();
    expect(coordinator.getGeneration()).toBeGreaterThan(genBeforeReset);

    let resolveNew!: () => void;
    const newPromise = coordinator.execute(
      'abort',
      () =>
        new Promise<void>((resolve) => {
          resolveNew = resolve;
        }),
    );
    expect(coordinator.getState().pendingAction).toBe('abort');

    resolveOld();
    const oldRes = await oldPromise;
    expect(oldRes.stale).toBe(true);
    expect(coordinator.getState().pendingAction).toBe('abort');

    resolveNew();
    const newRes = await newPromise;
    expect(newRes.ok).toBe(true);
    expect(coordinator.getState().pendingAction).toBeNull();
  });

  it('P1-14：错误重试严格绑定操作上下文，clearError 与上下文变化均失效旧重试目标，重试前重校验当前能力', async () => {
    const rebaseSnap = makeSnapshot({
      repoId: 'repo-ctx',
      stateVersion: 10,
      indexVersion: 4,
      headOid: 'aaaaaaa111111111111111111111111111111111',
      operationKind: 'Rebasing',
      operationStep: 1,
      operationTotal: 3,
      allowedActions: {
        hasStagedChanges: false,
        canCommit: false,
        canStage: true,
        canUnstage: false,
        canContinueOperation: false,
        canSkipOperation: true,
        canAbortOperation: true,
        canCreateBranchAtHead: true,
      },
    });
    const rebaseCtx = buildOperationContextFromSnapshot(rebaseSnap, 'op-rebase-1');

    const coordinator = createStatusBannerActionCoordinator();
    coordinator.setRepoId('repo-ctx');

    const lockErr: CommandError = {
      code: 'ExternalLock',
      message: 'rebase abort blocked by index.lock',
      retryable: true,
      details: null,
      operationId: 'op-rebase-1',
    };

    const failRes = await coordinator.execute(
      'abort',
      async () => {
        throw lockErr;
      },
      { context: rebaseCtx },
    );
    expect(failRes.ok).toBe(false);
    expect(coordinator.getState().lastFailedContext).toMatchObject({
      action: 'abort',
      repoId: 'repo-ctx',
      operationKind: 'Rebasing',
      operationToken: 'op-rebase-1',
      stateVersion: 10,
      indexVersion: 4,
      retryable: true,
    });

    // 1. 场景：外部结束 Rebase 并开始新的 Cherry-pick，旧 Abort 重试绝不可误杀新 Cherry-pick
    const cherrySnap = makeSnapshot({
      repoId: 'repo-ctx',
      stateVersion: 11,
      indexVersion: 5,
      headOid: 'bbbbbbb222222222222222222222222222222222',
      operationKind: 'CherryPicking',
      operationStep: 1,
      operationTotal: 2,
      allowedActions: {
        hasStagedChanges: false,
        canCommit: false,
        canStage: true,
        canUnstage: false,
        canContinueOperation: false,
        canSkipOperation: true,
        canAbortOperation: true,
        canCreateBranchAtHead: true,
      },
    });
    const cherryCtx = buildOperationContextFromSnapshot(cherrySnap, 'op-cherry-2');
    expect(isRetryTargetMatchingContext(coordinator.getState().lastFailedContext, cherryCtx)).toBe(
      false,
    );

    let abortCalls = 0;
    const staleRetryRes = await coordinator.retry(
      cherrySnap,
      {
        onAbortOperation: async () => {
          abortCalls += 1;
        },
      },
      { context: cherryCtx },
    );
    expect(staleRetryRes.skipped).toBe(true);
    expect(staleRetryRes.stale).toBe(true);
    expect(abortCalls).toBe(0);
    // 失效后旧重试目标被自动清理
    expect(coordinator.getState().lastFailedContext).toBeNull();
    expect(coordinator.getState().lastFailedAction).toBeNull();

    // 2. 场景：同仓同操作类型但操作令牌/版本变化 -> syncContext 立即失效旧重试目标
    await coordinator.execute(
      'abort',
      async () => {
        throw lockErr;
      },
      { context: rebaseCtx },
    );
    expect(coordinator.getState().lastFailedContext).not.toBeNull();
    const nextTokenCtx = buildOperationContextFromSnapshot(rebaseSnap, 'op-rebase-2');
    coordinator.syncContext(nextTokenCtx);
    expect(coordinator.getState().lastFailedContext).toBeNull();
    expect(coordinator.getState().lastFailedAction).toBeNull();

    // 3. 场景：clearError() 必须同步清空旧重试目标，之后即使上下文相同也绝不再派发
    await coordinator.execute(
      'abort',
      async () => {
        throw lockErr;
      },
      { context: rebaseCtx },
    );
    expect(coordinator.getState().lastFailedContext).not.toBeNull();
    coordinator.clearError();
    expect(coordinator.getState().actionError).toBeNull();
    expect(coordinator.getState().lastFailedAction).toBeNull();
    expect(coordinator.getState().lastFailedTargetPath).toBeNull();
    expect(coordinator.getState().lastFailedContext).toBeNull();

    const afterClearRetry = await coordinator.retry(
      rebaseSnap,
      {
        onAbortOperation: async () => {
          abortCalls += 1;
        },
      },
      { context: rebaseCtx },
    );
    expect(afterClearRetry.skipped).toBe(true);
    expect(abortCalls).toBe(0);

    // 4. 场景：上下文一致但快照当前动作能力已不再允许（canAbortOperation === false）-> 拒绝重试
    await coordinator.execute(
      'abort',
      async () => {
        throw lockErr;
      },
      { context: rebaseCtx },
    );
    const disallowedSnap = makeSnapshot({
      ...rebaseSnap,
      allowedActions: {
        ...rebaseSnap.allowedActions,
        canAbortOperation: false,
      },
    });
    const eligibilityDisallowed = evaluateRetryTargetEligibility(
      coordinator.getState().lastFailedContext,
      disallowedSnap,
      rebaseCtx,
      false,
      { onAbortOperation: async () => {} },
    );
    expect(eligibilityDisallowed.allowed).toBe(false);

    const blockedRetry = await coordinator.retry(
      disallowedSnap,
      {
        onAbortOperation: async () => {
          abortCalls += 1;
        },
      },
      { context: rebaseCtx },
    );
    expect(blockedRetry.skipped).toBe(true);
    expect(abortCalls).toBe(0);

    // 5. 场景：上下文一致且当前能力允许 -> 重试成功派发一次
    const validRetry = await coordinator.retry(
      rebaseSnap,
      {
        onAbortOperation: async () => {
          abortCalls += 1;
        },
      },
      { context: rebaseCtx },
    );
    expect(validRetry.ok).toBe(true);
    expect(validRetry.skipped).toBe(false);
    expect(abortCalls).toBe(1);
    expect(coordinator.getState().lastFailedContext).toBeNull();
  });
});

describe('10C.3 FileList：树形/扁平切换、两列状态、半选三态、Space 往返与批量操作（a06）', () => {
  const mixedFiles: readonly FileStatusEntry[] = [
    makeFileEntry('README.md', {
      indexStatus: 'Unmodified',
      worktreeStatus: 'Untracked',
    }),
    makeFileEntry('src/core/added.ts', {
      indexStatus: 'Added',
      worktreeStatus: 'Unmodified',
    }),
    makeFileEntry('src/core/partial.ts', {
      indexStatus: 'Modified',
      worktreeStatus: 'Modified',
    }),
    makeFileEntry('src/ui/deleted.ts', {
      indexStatus: 'Unmodified',
      worktreeStatus: 'Deleted',
    }),
    makeFileEntry('src/ui/new-name.ts', {
      displayPath: 'src/ui/new-name.ts',
      oldPath: 'src/ui/old-name.ts',
      indexStatus: 'Renamed',
      worktreeStatus: 'Unmodified',
    }),
    makeFileEntry('src/conflict/merge.ts', {
      indexStatus: 'Conflicted',
      worktreeStatus: 'Conflicted',
      isConflicted: true,
    }),
  ];

  it('精确计算两列状态徽标、重命名标签、复选框三态与 Space 目标意图', () => {
    expect(computeCheckboxState(mixedFiles[0])).toBe('unchecked'); // Untracked
    expect(computeCheckboxState(mixedFiles[1])).toBe('checked'); // Added in index
    expect(computeCheckboxState(mixedFiles[2])).toBe('indeterminate'); // Modified + Modified
    expect(computeCheckboxState(mixedFiles[3])).toBe('unchecked'); // Deleted in worktree
    expect(computeCheckboxState(mixedFiles[4])).toBe('checked'); // Renamed in index
    expect(computeCheckboxState(mixedFiles[5])).toBe('unchecked'); // Conflicted

    // 边界：暂存区删除 + 工作区重建同名未跟踪文件 -> 同样属于半选态
    const deletedAndRecreated = makeFileEntry('src/recreated.ts', {
      indexStatus: 'Deleted',
      worktreeStatus: 'Untracked',
    });
    expect(computeCheckboxState(deletedAndRecreated)).toBe('indeterminate');

    // Space 切换语义：半选 -> 暂存全量，全选 -> 取消暂存，未选/未跟踪/冲突 -> 暂存
    expect(resolveSpaceToggleAction(mixedFiles[0])).toBe('stage');
    expect(resolveSpaceToggleAction(mixedFiles[1])).toBe('unstage');
    expect(resolveSpaceToggleAction(mixedFiles[2])).toBe('stage');
    expect(resolveSpaceToggleAction(mixedFiles[3])).toBe('stage');
    expect(resolveSpaceToggleAction(mixedFiles[4])).toBe('unstage');
    expect(resolveSpaceToggleAction(mixedFiles[5])).toBe('stage');

    // 状态徽标与重命名展示
    expect(getFileChangeStatusBadge('Untracked').code).toBe('?');
    expect(getFileChangeStatusBadge('Added').code).toBe('A');
    expect(getFileChangeStatusBadge('Modified').code).toBe('M');
    expect(getFileChangeStatusBadge('Deleted').code).toBe('D');
    expect(getFileChangeStatusBadge('Renamed').code).toBe('R');
    expect(getFileChangeStatusBadge('Conflicted').code).toBe('!');

    const renamedLabel = formatFileDisplayLabel(mixedFiles[4]);
    expect(renamedLabel.renameFrom).toBe('src/ui/old-name.ts');
    expect(renamedLabel.fullDisplay).toBe('src/ui/old-name.ts -> src/ui/new-name.ts');

    // Stage All / Unstage All 目标路径计算（P1-03：Renamed 撤销返回 [oldPath, repoPath]）
    expect(getStageablePaths(mixedFiles)).toEqual([
      'README.md',
      'src/core/partial.ts',
      'src/ui/deleted.ts',
      'src/conflict/merge.ts',
    ]);
    expect(getUnstageablePaths(mixedFiles)).toEqual([
      'src/core/added.ts',
      'src/core/partial.ts',
      'src/ui/old-name.ts',
      'src/ui/new-name.ts',
    ]);
  });

  it('P1-03：单文件与批量重命名 Unstage 返回去重后的 [oldPath, repoPath]，Copied 保持单目标语义', async () => {
    const renamedEntry = makeFileEntry('src/ui/new-name.ts', {
      oldPath: 'src/ui/old-name.ts',
      indexStatus: 'Renamed',
      worktreeStatus: 'Unmodified',
    });
    const renamedNoOldPath = makeFileEntry('src/ui/no-old.ts', {
      oldPath: null,
      indexStatus: 'Renamed',
      worktreeStatus: 'Unmodified',
    });
    const renamedSamePath = makeFileEntry('src/ui/same.ts', {
      oldPath: 'src/ui/same.ts',
      indexStatus: 'Renamed',
      worktreeStatus: 'Unmodified',
    });
    const copiedEntry = makeFileEntry('src/ui/copied.ts', {
      oldPath: 'src/ui/origin.ts',
      indexStatus: 'Copied',
      worktreeStatus: 'Unmodified',
    });
    const overlappingAddedAtOldPath = makeFileEntry('src/ui/old-name.ts', {
      indexStatus: 'Added',
      worktreeStatus: 'Unmodified',
    });

    // 单文件路径计算
    expect(resolveUnstagePathsForEntry(renamedEntry)).toEqual([
      'src/ui/old-name.ts',
      'src/ui/new-name.ts',
    ]);
    expect(resolveToggleTargetPaths(renamedEntry, 'unstage')).toEqual([
      'src/ui/old-name.ts',
      'src/ui/new-name.ts',
    ]);
    expect(resolveUnstagePathsForEntry(renamedNoOldPath)).toEqual(['src/ui/no-old.ts']);
    expect(resolveUnstagePathsForEntry(renamedSamePath)).toEqual(['src/ui/same.ts']);
    // Copied 必须保持单目标语义，绝不附带 oldPath
    expect(resolveUnstagePathsForEntry(copiedEntry)).toEqual(['src/ui/copied.ts']);
    expect(resolveToggleTargetPaths(copiedEntry, 'unstage')).toEqual(['src/ui/copied.ts']);

    // 批量 Unstage All：重命名展开双路径、与同路径条目去重且顺序确定，Copied 仅传新路径
    const batchFiles: readonly FileStatusEntry[] = [
      renamedEntry,
      overlappingAddedAtOldPath,
      copiedEntry,
    ];
    expect(getUnstageablePaths(batchFiles)).toEqual([
      'src/ui/old-name.ts',
      'src/ui/new-name.ts',
      'src/ui/copied.ts',
    ]);

    // 协调器单文件重命名 Unstage 与 Copied Unstage 实际回调参数校验
    const coordinator = createFileListActionCoordinator();
    const unstageCalls: string[][] = [];

    const renameRes = await coordinator.runStageToggle(renamedEntry, {
      onUnstagePaths: async (paths) => {
        unstageCalls.push(paths);
      },
    });
    expect(renameRes.ok).toBe(true);
    expect(renameRes.intent).toBe('unstage');
    expect(renameRes.paths).toEqual(['src/ui/old-name.ts', 'src/ui/new-name.ts']);

    const copiedRes = await coordinator.runStageToggle(copiedEntry, {
      onUnstagePaths: async (paths) => {
        unstageCalls.push(paths);
      },
    });
    expect(copiedRes.ok).toBe(true);
    expect(copiedRes.paths).toEqual(['src/ui/copied.ts']);

    const bulkUnstageCalls: string[][] = [];
    const bulkRes = await coordinator.runUnstageAll(
      batchFiles,
      undefined,
      async (paths) => {
        bulkUnstageCalls.push(paths);
      },
    );
    expect(bulkRes.ok).toBe(true);
    expect(unstageCalls).toEqual([
      ['src/ui/old-name.ts', 'src/ui/new-name.ts'],
      ['src/ui/copied.ts'],
    ]);
    expect(bulkUnstageCalls).toEqual([
      ['src/ui/old-name.ts', 'src/ui/new-name.ts', 'src/ui/copied.ts'],
    ]);
  });

  it('支持树形（tree）与扁平（flat）视图切换、目录折叠展开，以及 SSR 渲染验证三态与两列状态', () => {
    const tree = buildFileTree(mixedFiles);
    expect(tree.map((node) => `${node.kind}:${node.name}`)).toEqual([
      'dir:src',
      'file:README.md',
    ]);

    const srcDir = tree[0];
    expect(srcDir.kind).toBe('dir');
    if (srcDir.kind === 'dir') {
      expect(srcDir.fileCount).toBe(5);
      expect(srcDir.conflictCount).toBe(1);
    }

    const expandedRows = flattenVisibleFileItems(mixedFiles, 'tree');
    expect(expandedRows.some((r) => r.kind === 'dir' && r.dirPath === 'src/core')).toBe(true);
    expect(
      expandedRows.some((r) => r.kind === 'file' && r.repoPath === 'src/core/partial.ts'),
    ).toBe(true);

    // 折叠 src/core 目录后，其下文件隐藏而其他目录与根文件保留
    const collapsedRows = flattenVisibleFileItems(mixedFiles, 'tree', ['src/core']);
    expect(collapsedRows.some((r) => r.kind === 'dir' && r.dirPath === 'src/core')).toBe(true);
    expect(
      collapsedRows.some((r) => r.kind === 'file' && r.repoPath === 'src/core/partial.ts'),
    ).toBe(false);
    expect(
      collapsedRows.some((r) => r.kind === 'file' && r.repoPath === 'src/ui/deleted.ts'),
    ).toBe(true);

    // 扁平视图：无目录行，按路径确定性展示全部 6 条文件
    const flatRows = flattenVisibleFileItems(mixedFiles, 'flat');
    expect(flatRows.every((r) => r.kind === 'file')).toBe(true);
    expect(flatRows).toHaveLength(6);

    // SSR 渲染树形视图：验证目录行、三态 aria-checked="mixed"/"true"/"false"、重命名、冲突与两列状态
    const treeRender = render(FileList, {
      props: {
        repoId: 'repo-10c3',
        files: mixedFiles,
        viewMode: 'tree',
        selectedPath: 'src/core/partial.ts',
        allowedActions: {
          hasStagedChanges: true,
          canCommit: false,
          canStage: true,
          canUnstage: true,
          canContinueOperation: false,
          canSkipOperation: false,
          canAbortOperation: false,
          canCreateBranchAtHead: true,
        },
      },
    });
    expect(treeRender.body).toContain('data-view-mode="tree"');
    expect(treeRender.body).toContain('data-testid="file-list-dir-row"');
    expect(treeRender.body).toContain('data-dir-path="src/core"');
    expect(treeRender.body).toContain('aria-checked="mixed"');
    expect(treeRender.body).toContain('aria-checked="true"');
    expect(treeRender.body).toContain('aria-checked="false"');
    expect(treeRender.body).toContain('data-testid="file-rename-from"');
    expect(treeRender.body).toContain('src/ui/old-name.ts');
    expect(treeRender.body).toContain('data-testid="file-conflict-badge"');
    expect(treeRender.body).toContain('data-testid="file-status-index"');
    expect(treeRender.body).toContain('data-testid="file-status-worktree"');
    expect(treeRender.body).toContain('data-testid="file-list-stage-all"');
    expect(treeRender.body).toContain('data-testid="file-list-unstage-all"');

    // SSR 渲染扁平视图：无目录行，直接展示完整路径与目录前缀
    const flatRender = render(FileList, {
      props: {
        repoId: 'repo-10c3',
        files: mixedFiles,
        viewMode: 'flat',
      },
    });
    expect(flatRender.body).toContain('data-view-mode="flat"');
    expect(flatRender.body).not.toContain('data-testid="file-list-dir-row"');
    expect(flatRender.body).toContain('src/core/');
  });

  it('键盘导航与 Space 裁决：支持 ArrowUp/ArrowDown/Home/End/目录折叠、忽略 repeat 与修饰键组合', () => {
    const rows = flattenVisibleFileItems(mixedFiles, 'tree');
    expect(rows[0]?.kind).toBe('dir');

    // ArrowDown / ArrowUp / End / Home
    const down1 = resolveFileListKeyAction(rows, rows[0].id, { key: 'ArrowDown' });
    expect(down1).toEqual({
      type: 'select',
      rowId: rows[1].id,
      repoPath: rows[1].kind === 'file' ? rows[1].repoPath : null,
    });

    const upBack = resolveFileListKeyAction(rows, rows[1].id, { key: 'ArrowUp' });
    expect(upBack).toEqual({
      type: 'select',
      rowId: rows[0].id,
      repoPath: null,
    });

    const endAction = resolveFileListKeyAction(rows, rows[0].id, { key: 'End' });
    expect(endAction).toEqual({
      type: 'select',
      rowId: 'file:README.md',
      repoPath: 'README.md',
    });

    // ArrowLeft 折叠已展开目录，ArrowRight 展开已折叠目录
    expect(
      resolveFileListKeyAction(rows, 'dir:src/core', { key: 'ArrowLeft' }),
    ).toEqual({
      type: 'collapse_dir',
      dirPath: 'src/core',
    });

    const collapsedRows = flattenVisibleFileItems(mixedFiles, 'tree', ['src/core']);
    expect(
      resolveFileListKeyAction(collapsedRows, 'dir:src/core', { key: 'ArrowRight' }),
    ).toEqual({
      type: 'expand_dir',
      dirPath: 'src/core',
    });

    // Space 在半选文件上触发 stage（暂存全量），在全选文件上触发 unstage
    const partialSpace = resolveFileListKeyAction(rows, 'file:src/core/partial.ts', {
      key: ' ',
      code: 'Space',
    });
    expect(partialSpace.type).toBe('toggle_stage');
    if (partialSpace.type === 'toggle_stage') {
      expect(partialSpace.intent).toBe('stage');
      expect(partialSpace.entry.repoPath).toBe('src/core/partial.ts');
    }

    const stagedSpace = resolveFileListKeyAction(rows, 'file:src/core/added.ts', {
      key: ' ',
      code: 'Space',
    });
    expect(stagedSpace.type).toBe('toggle_stage');
    if (stagedSpace.type === 'toggle_stage') {
      expect(stagedSpace.intent).toBe('unstage');
    }

    // Space 长按连发（repeat: true）与已拦截事件（defaultPrevented: true）必须忽略
    expect(
      resolveFileListKeyAction(rows, 'file:src/core/partial.ts', {
        key: ' ',
        code: 'Space',
        repeat: true,
      }),
    ).toEqual({ type: 'none' });
    expect(
      resolveFileListKeyAction(rows, 'file:src/core/partial.ts', {
        key: ' ',
        code: 'Space',
        defaultPrevented: true,
      }),
    ).toEqual({ type: 'none' });

    // Cmd/Ctrl 组合快捷键绝不在文件列表内部越界拦截
    expect(
      resolveFileListKeyAction(rows, 'file:src/core/partial.ts', {
        key: 'c',
        code: 'KeyC',
        metaKey: true,
      }),
    ).toEqual({ type: 'none' });
    expect(
      resolveFileListKeyAction(rows, 'file:src/core/partial.ts', {
        key: 'z',
        code: 'KeyZ',
        ctrlKey: true,
      }),
    ).toEqual({ type: 'none' });
  });

  it('P1-15 & P2-09：无真实选中路径时 Space 绝不默认选中第一行触发写；Space 与复选框统一受活动仓库、能力与处理器门控', async () => {
    const flatRows = flattenVisibleFileItems(mixedFiles, 'flat');
    const unstagedEntry = mixedFiles[0]; // README.md (Untracked -> stage)
    const stagedEntry = mixedFiles[1]; // src/core/added.ts (Added -> unstage)

    // 1. currentRowId === null（无当前行）按 Space 必须返回 none，绝不默认选中第一行
    expect(
      resolveFileListKeyAction(flatRows, null, { key: ' ', code: 'Space' }),
    ).toEqual({ type: 'none' });

    // 2. 仅通过 Tab 聚焦第一行，但 selectedPath === null（无真实选中）按 Space 必须返回 none
    expect(
      resolveFileListKeyAction(
        flatRows,
        flatRows[0].id,
        { key: ' ', code: 'Space' },
        { selectedPath: null, hasRepo: true },
      ),
    ).toEqual({ type: 'none' });

    // 3. 真实选中路径与聚焦行不一致时，Space 也不得对未选中行触发写
    expect(
      resolveFileListKeyAction(
        flatRows,
        'file:README.md',
        { key: ' ', code: 'Space' },
        { selectedPath: 'src/core/added.ts', hasRepo: true },
      ),
    ).toEqual({ type: 'none' });

    // 4. 无活动仓库时，Space 与复选框能力判定均阻断
    expect(
      resolveFileListKeyAction(
        flatRows,
        'file:README.md',
        { key: ' ', code: 'Space' },
        { selectedPath: 'README.md', hasRepo: false },
      ),
    ).toEqual({ type: 'none' });
    expect(
      evaluateFileStageToggleEligibility({
        entry: unstagedEntry,
        hasRepo: false,
      }),
    ).toEqual({ allowed: false, intent: 'stage', reason: 'no_repo' });

    // 5. canStage === false 时，Space、复选框判定与协调器均阻断暂存
    const cannotStageAllowed: AllowedActions = {
      hasStagedChanges: true,
      canCommit: true,
      canStage: false,
      canUnstage: true,
      canContinueOperation: false,
      canSkipOperation: false,
      canAbortOperation: false,
      canCreateBranchAtHead: true,
    };
    expect(
      resolveFileListKeyAction(
        flatRows,
        'file:README.md',
        { key: ' ', code: 'Space' },
        {
          selectedPath: 'README.md',
          hasRepo: true,
          allowedActions: cannotStageAllowed,
        },
      ),
    ).toEqual({ type: 'none' });
    expect(
      evaluateFileStageToggleEligibility({
        entry: unstagedEntry,
        hasRepo: true,
        allowedActions: cannotStageAllowed,
      }),
    ).toEqual({ allowed: false, intent: 'stage', reason: 'cannot_stage' });

    // 6. canUnstage === false 时，Space、复选框判定与协调器均阻断取消暂存
    const cannotUnstageAllowed: AllowedActions = {
      hasStagedChanges: true,
      canCommit: true,
      canStage: true,
      canUnstage: false,
      canContinueOperation: false,
      canSkipOperation: false,
      canAbortOperation: false,
      canCreateBranchAtHead: true,
    };
    expect(
      resolveFileListKeyAction(
        flatRows,
        'file:src/core/added.ts',
        { key: ' ', code: 'Space' },
        {
          selectedPath: 'src/core/added.ts',
          hasRepo: true,
          allowedActions: cannotUnstageAllowed,
        },
      ),
    ).toEqual({ type: 'none' });
    expect(
      evaluateFileStageToggleEligibility({
        entry: stagedEntry,
        hasRepo: true,
        allowedActions: cannotUnstageAllowed,
      }),
    ).toEqual({ allowed: false, intent: 'unstage', reason: 'cannot_unstage' });

    // 7. 协调器层面同样拒绝无选择（Space 模式）、能力不足与无活动仓库调用
    const coordinator = createFileListActionCoordinator();
    let stageCalled = 0;
    let unstageCalled = 0;

    const blockedNoSelection = await coordinator.runStageToggle(
      unstagedEntry,
      {
        onStagePaths: async () => {
          stageCalled += 1;
        },
      },
      {
        repoId: 'repo-10c3',
        hasRepo: true,
        requireSelected: true,
        selectedPath: null,
      },
    );
    expect(blockedNoSelection.skipped).toBe(true);

    const blockedCanStage = await coordinator.runStageToggle(
      unstagedEntry,
      {
        onStagePaths: async () => {
          stageCalled += 1;
        },
      },
      {
        repoId: 'repo-10c3',
        hasRepo: true,
        allowedActions: cannotStageAllowed,
      },
    );
    expect(blockedCanStage.skipped).toBe(true);

    const blockedCanUnstage = await coordinator.runStageToggle(
      stagedEntry,
      {
        onUnstagePaths: async () => {
          unstageCalled += 1;
        },
      },
      {
        repoId: 'repo-10c3',
        hasRepo: true,
        allowedActions: cannotUnstageAllowed,
      },
    );
    expect(blockedCanUnstage.skipped).toBe(true);

    expect(stageCalled).toBe(0);
    expect(unstageCalled).toBe(0);

    // 8. SSR 验证：当 canStage=false 或未提供处理器时，对应复选框与批量按钮均被禁用
    const gatedRender = render(FileList, {
      props: {
        repoId: 'repo-10c3',
        files: [unstagedEntry, stagedEntry],
        allowedActions: cannotStageAllowed,
        onStagePaths: () => {},
        onUnstagePaths: () => {},
      },
    });
    // README.md 需要 stage，因 canStage=false 必须禁用
    expect(gatedRender.body).toMatch(
      /\bdisabled\b[^>]*aria-disabled="true"[^>]*data-testid="file-list-checkbox"[^>]*data-checkbox-path="README\.md"/,
    );
    // src/core/added.ts 需要 unstage，canUnstage=true 且绑定了 onUnstagePaths 应启用
    expect(gatedRender.body).not.toMatch(
      /\bdisabled\b[^>]*data-testid="file-list-checkbox"[^>]*data-checkbox-path="src\/core\/added\.ts"/,
    );
    // 未绑定 onStageAll / onUnstageAll 时批量按钮必须禁用（P2-09）
    expect(gatedRender.body).toMatch(
      /data-testid="file-list-stage-all"[^>]*\bdisabled\b/,
    );
    expect(gatedRender.body).toMatch(
      /data-testid="file-list-unstage-all"[^>]*\bdisabled\b/,
    );
  });
});

describe('10C.3 FileList：快照刷新后选中与滚动锚点稳定、异步动作失败绝不显示假成功（a06）', () => {
  it('快照刷新后保持仍在场的选中路径，或平滑落到相邻有效项', () => {
    const prevFiles: readonly FileStatusEntry[] = [
      makeFileEntry('a.ts'),
      makeFileEntry('b.ts'),
      makeFileEntry('c.ts'),
      makeFileEntry('d.ts'),
    ];

    // 1. 原选中路径仍存在（即使列表前插了新文件）-> 精确保持 b.ts
    const insertedFiles: readonly FileStatusEntry[] = [
      makeFileEntry('00-new.ts'),
      makeFileEntry('a.ts'),
      makeFileEntry('b.ts', { indexStatus: 'Modified', worktreeStatus: 'Unmodified' }),
      makeFileEntry('c.ts'),
      makeFileEntry('d.ts'),
    ];
    expect(resolveNextSelectionAfterSnapshot(prevFiles, insertedFiles, 'b.ts')).toBe('b.ts');

    // 2. 中间选中项 b.ts 消失 -> 平滑落到相邻下一项 c.ts
    const removedMiddle: readonly FileStatusEntry[] = [
      makeFileEntry('a.ts'),
      makeFileEntry('c.ts'),
      makeFileEntry('d.ts'),
    ];
    expect(resolveNextSelectionAfterSnapshot(prevFiles, removedMiddle, 'b.ts')).toBe('c.ts');

    // 3. 末尾选中项 d.ts 消失 -> 平滑落到相邻上一项 c.ts
    const removedLast: readonly FileStatusEntry[] = [
      makeFileEntry('a.ts'),
      makeFileEntry('b.ts'),
      makeFileEntry('c.ts'),
    ];
    expect(resolveNextSelectionAfterSnapshot(prevFiles, removedLast, 'd.ts')).toBe('c.ts');

    // 4. 所有变更已清空 -> 返回 null
    expect(resolveNextSelectionAfterSnapshot(prevFiles, [], 'a.ts')).toBeNull();
  });

  it('快照刷新后保留滚动锚点不跳回顶部（支持顶部插行偏移补偿、锚点行消失平滑保位与视口钳位）', () => {
    const rowHeight = 28;
    const viewportHeight = 140; // 可见 5 行
    const initialFiles = Array.from({ length: 20 }, (_, i) =>
      makeFileEntry(`src/file-${String(i).padStart(2, '0')}.ts`),
    );
    const initialRows = flattenVisibleFileItems(initialFiles, 'flat');

    // 滚动到第 10 行偏移 +6px 处（scrollTop = 286）
    const anchor = captureScrollAnchor(initialRows, 10 * rowHeight + 6, rowHeight);
    expect(anchor.anchorRowId).toBe('file:src/file-10.ts');
    expect(anchor.anchorIndex).toBe(10);
    expect(anchor.offsetWithinRow).toBe(6);

    // 1. 顶部插入 2 个新文件，file-10 下移至索引 12 -> 滚动位置补偿至 12 * 28 + 6 = 342，视口内容纹丝不动
    const withPrepended = [
      makeFileEntry('aaa-1.ts'),
      makeFileEntry('aaa-2.ts'),
      ...initialFiles,
    ];
    const prependedRows = flattenVisibleFileItems(withPrepended, 'flat');
    const restoredPrepended = restoreScrollTopAfterSnapshot(
      prependedRows,
      anchor,
      rowHeight,
      viewportHeight,
    );
    expect(restoredPrepended).toBe(12 * rowHeight + 6);
    expect(restoredPrepended).toBeGreaterThan(0);

    // 2. 锚点行 file-10 被提交/移除消失 -> 停留在原索引位置附近（286），绝不跳回顶部 0！
    const withoutAnchor = initialFiles.filter((f) => f.repoPath !== 'src/file-10.ts');
    const withoutAnchorRows = flattenVisibleFileItems(withoutAnchor, 'flat');
    const restoredWithoutAnchor = restoreScrollTopAfterSnapshot(
      withoutAnchorRows,
      anchor,
      rowHeight,
      viewportHeight,
    );
    expect(restoredWithoutAnchor).toBe(10 * rowHeight + 6);
    expect(restoredWithoutAnchor).not.toBe(0);

    // 3. 列表大幅缩短为 8 行（总高 224，最大合法 scrollTop = 224 - 140 = 84）-> 安全钳位至 84 且非 0
    const shortenedFiles = initialFiles.slice(0, 8);
    const shortenedRows = flattenVisibleFileItems(shortenedFiles, 'flat');
    const restoredShortened = restoreScrollTopAfterSnapshot(
      shortenedRows,
      anchor,
      rowHeight,
      viewportHeight,
    );
    expect(restoredShortened).toBe(8 * rowHeight - viewportHeight);
  });

  it('异步动作失败时立即回滚 pending 态、保留真实快照复选态并展示结构化错误，绝不显示假勾选成功', async () => {
    const unstagedEntry = makeFileEntry('src/app.ts', {
      indexStatus: 'Unmodified',
      worktreeStatus: 'Modified',
    });
    const partialEntry = makeFileEntry('src/lib.ts', {
      indexStatus: 'Modified',
      worktreeStatus: 'Modified',
    });
    const stagedEntry = makeFileEntry('src/done.ts', {
      indexStatus: 'Added',
      worktreeStatus: 'Unmodified',
    });
    const snapshotFiles: readonly FileStatusEntry[] = [
      unstagedEntry,
      partialEntry,
      stagedEntry,
    ];
    const allowed: AllowedActions = {
      hasStagedChanges: true,
      canCommit: true,
      canStage: true,
      canUnstage: true,
      canContinueOperation: false,
      canSkipOperation: false,
      canAbortOperation: false,
      canCreateBranchAtHead: true,
    };

    const history: FileListActionState[] = [];
    const coordinator = createFileListActionCoordinator((next) => {
      history.push(next);
    });

    // 1. 单文件 Stage 失败（ExternalLock）
    let rejectStage: ((reason?: unknown) => void) | undefined;
    const lockError: CommandError = {
      code: 'ExternalLock',
      message: 'Unable to create .git/index.lock: File exists.',
      retryable: true,
      details: null,
    };

    const stagePromise = coordinator.runStageToggle(unstagedEntry, {
      onStagePaths: () =>
        new Promise<void>((_resolve, reject) => {
          rejectStage = reject;
        }),
    });

    // 执行中：仅标记 pending，真实复选状态未乐观修改，并发重入被忽略
    expect(coordinator.isPathPending('src/app.ts')).toBe(true);
    expect(coordinator.getState().optimisticCheckboxMutated).toBe(false);
    expect(computeCheckboxState(unstagedEntry)).toBe('unchecked');

    const dupToggle = await coordinator.runStageToggle(unstagedEntry, {
      onStagePaths: async () => {},
    });
    expect(dupToggle.skipped).toBe(true);

    rejectStage?.(lockError);
    const failedStage = await stagePromise;
    expect(failedStage.ok).toBe(false);
    expect(failedStage.skipped).toBe(false);
    expect(failedStage.error?.code).toBe('ExternalLock');

    // 失败回滚：pending 清空、错误可见、真实复选态仍为 unchecked（绝无假成功！）
    expect(coordinator.isPathPending('src/app.ts')).toBe(false);
    expect(coordinator.getState().pendingPaths).toEqual([]);
    expect(coordinator.getState().lastActionError?.code).toBe('ExternalLock');
    expect(computeCheckboxState(unstagedEntry)).toBe('unchecked');

    // 验证 SSR 渲染在传入该错误时：展示错误条且 src/app.ts 复选框严格保持 aria-checked="false"
    const failedRender = render(FileList, {
      props: {
        repoId: 'repo-10c3',
        files: snapshotFiles,
        allowedActions: allowed,
        lastError: coordinator.getState().lastActionError,
      },
    });
    expect(failedRender.body).toContain('data-testid="file-list-error"');
    expect(failedRender.body).toContain('ExternalLock');
    expect(failedRender.body).toMatch(
      /aria-checked="false"[^>]*data-checkbox-path="src\/app\.ts"/,
    );

    // 2. Stage All 失败：全部 pending 路径回滚并报告结构化错误
    const stageAllCalls: string[][] = [];
    const failedStageAll = await coordinator.runStageAll(
      snapshotFiles,
      allowed,
      async (paths) => {
        stageAllCalls.push(paths);
        throw new Error('git add failed unexpectedly');
      },
    );
    expect(stageAllCalls).toEqual([['src/app.ts', 'src/lib.ts']]);
    expect(failedStageAll.ok).toBe(false);
    expect(failedStageAll.error?.code).toBe('Internal');
    expect(coordinator.getState().pendingBulkAction).toBeNull();
    expect(coordinator.getState().pendingPaths).toEqual([]);
    expect(coordinator.getState().lastActionError?.message).toBe(
      'git add failed unexpectedly',
    );
    expect(computeCheckboxState(unstagedEntry)).toBe('unchecked');
    expect(computeCheckboxState(partialEntry)).toBe('indeterminate');

    // 3. Unstage All 成功后清空错误并结束 pending
    const unstageAllCalls: string[][] = [];
    const okUnstageAll = await coordinator.runUnstageAll(
      snapshotFiles,
      allowed,
      async (paths) => {
        unstageAllCalls.push(paths);
      },
    );
    expect(unstageAllCalls).toEqual([['src/lib.ts', 'src/done.ts']]);
    expect(okUnstageAll.ok).toBe(true);
    expect(coordinator.getState().pendingBulkAction).toBeNull();
    expect(coordinator.getState().lastActionError).toBeNull();
    expect(history.every((item) => item.optimisticCheckboxMutated === false)).toBe(true);
  });

  it('P1-13：FileList 跨仓切换与同仓并发按代际与请求令牌隔离，旧仓同名文件迟到成功/失败绝不污染新仓 pending 与 error', async () => {
    const sharedFile = makeFileEntry('src/shared.ts', {
      indexStatus: 'Unmodified',
      worktreeStatus: 'Modified',
    });
    const fileA = makeFileEntry('src/a.ts', {
      indexStatus: 'Unmodified',
      worktreeStatus: 'Modified',
    });
    const fileB = makeFileEntry('src/b.ts', {
      indexStatus: 'Unmodified',
      worktreeStatus: 'Modified',
    });

    const coordinator = createFileListActionCoordinator();
    const genA = coordinator.setRepoId('repo-a');

    // 1. A 仓暂存 src/shared.ts（延迟完成）
    let resolveRepoA!: () => void;
    const promiseA = coordinator.runStageToggle(
      sharedFile,
      {
        onStagePaths: () =>
          new Promise<void>((resolve) => {
            resolveRepoA = resolve;
          }),
      },
      { repoId: 'repo-a' },
    );
    expect(coordinator.isPathPending('src/shared.ts')).toBe(true);

    // 2. 切到 B 仓，B 仓同样暂存同名 src/shared.ts
    const genB = coordinator.setRepoId('repo-b');
    expect(genB).toBeGreaterThan(genA);
    expect(coordinator.isPathPending('src/shared.ts')).toBe(false);

    let resolveRepoB!: () => void;
    const promiseB = coordinator.runStageToggle(
      sharedFile,
      {
        onStagePaths: () =>
          new Promise<void>((resolve) => {
            resolveRepoB = resolve;
          }),
      },
      { repoId: 'repo-b' },
    );
    expect(coordinator.isPathPending('src/shared.ts')).toBe(true);

    // 3. A 仓同名文件请求迟到成功：绝不得清除 B 仓 src/shared.ts 的 pending
    resolveRepoA();
    const resA = await promiseA;
    expect(resA.stale).toBe(true);
    expect(resA.ok).toBe(false);
    expect(coordinator.isPathPending('src/shared.ts')).toBe(true);
    expect(coordinator.getState().pendingPaths).toEqual(['src/shared.ts']);
    expect(coordinator.getState().repoId).toBe('repo-b');

    resolveRepoB();
    const resB = await promiseB;
    expect(resB.ok).toBe(true);
    expect(resB.stale).toBe(false);
    expect(coordinator.isPathPending('src/shared.ts')).toBe(false);

    // 4. B 仓批量 Stage All 失败迟到于切仓到 C 仓之后：绝不覆盖 C 仓错误或清理 C 仓 pending
    let rejectBulkB!: (reason?: unknown) => void;
    const bulkPromiseB = coordinator.runStageAll(
      [sharedFile],
      undefined,
      () =>
        new Promise<void>((_resolve, reject) => {
          rejectBulkB = reject;
        }),
      { repoId: 'repo-b' },
    );
    expect(coordinator.getState().pendingBulkAction).toBe('stage_all');

    const genC = coordinator.setRepoId('repo-c');
    expect(genC).toBeGreaterThan(genB);

    let resolveRepoC!: () => void;
    const promiseC = coordinator.runStageToggle(
      sharedFile,
      {
        onStagePaths: () =>
          new Promise<void>((resolve) => {
            resolveRepoC = resolve;
          }),
      },
      { repoId: 'repo-c' },
    );
    expect(coordinator.isPathPending('src/shared.ts')).toBe(true);

    rejectBulkB({
      code: 'ExternalLock',
      message: 'repo-b bulk stage lock',
      retryable: true,
      details: null,
    });
    const bulkResB = await bulkPromiseB;
    expect(bulkResB.stale).toBe(true);
    expect(coordinator.isPathPending('src/shared.ts')).toBe(true);
    expect(coordinator.getState().lastActionError).toBeNull();
    expect(coordinator.getState().repoId).toBe('repo-c');

    resolveRepoC();
    await promiseC;
    expect(coordinator.isPathPending('src/shared.ts')).toBe(false);

    // 5. 同仓并发两个不同文件：只清理各自请求 token 对应的 pending 路径
    let resolveFileA!: () => void;
    let resolveFileB!: () => void;
    const pFileA = coordinator.runStageToggle(
      fileA,
      {
        onStagePaths: () =>
          new Promise<void>((resolve) => {
            resolveFileA = resolve;
          }),
      },
      { repoId: 'repo-c' },
    );
    const pFileB = coordinator.runStageToggle(
      fileB,
      {
        onStagePaths: () =>
          new Promise<void>((resolve) => {
            resolveFileB = resolve;
          }),
      },
      { repoId: 'repo-c' },
    );
    expect(coordinator.isPathPending('src/a.ts')).toBe(true);
    expect(coordinator.isPathPending('src/b.ts')).toBe(true);

    resolveFileA();
    await pFileA;
    expect(coordinator.isPathPending('src/a.ts')).toBe(false);
    expect(coordinator.isPathPending('src/b.ts')).toBe(true);

    resolveFileB();
    await pFileB;
    expect(coordinator.isPathPending('src/b.ts')).toBe(false);
  });
});

describe('10C.3 静态纪律校验：Svelte 5 Runes、Design Token 与 lint 规范', () => {
  it('StatusBanner.svelte 与 FileList.svelte 严格遵守 Svelte 5 Runes、Token 纪律与零违禁模式', () => {
    const componentPaths = [
      'src/components/working-copy/StatusBanner.svelte',
      'src/components/working-copy/FileList.svelte',
    ];

    for (const relPath of componentPaths) {
      const source = fs.readFileSync(path.join(REPO_ROOT, relPath), 'utf8');

      // 严禁违禁类型强转、调试日志、TS 屏蔽指令、跨层 Tauri 导入与越界剪贴板写入
      expect(source).not.toMatch(/\bas\s+unknown\s+as\b/);
      expect(source).not.toMatch(/\bconsole\.(?:log|debug)\s*\(/);
      expect(source).not.toMatch(/@ts-(?:ignore|nocheck)\b/);
      expect(source).not.toContain('@tauri-apps/api');
      expect(source).not.toContain('navigator.clipboard');

      // 严格 Svelte 5 Runes，零 Svelte 4 遗留语法与已弃用 {@const}
      expect(source).toContain('<script module lang="ts">');
      expect(source).toContain('$props()');
      expect(source).not.toMatch(/\bexport\s+let\b/);
      expect(source).not.toMatch(/^\s*\$:\s+/m);
      expect(source).not.toContain('createEventDispatcher');
      expect(source).not.toContain('{@const');

      // 样式严格使用 app.css Design Tokens，零硬编码 px / em
      const styleMatch = /<style[^>]*>([\s\S]*?)<\/style>/i.exec(source);
      expect(styleMatch).not.toBeNull();
      const styleBody = (styleMatch?.[1] ?? '').replace(/\/\*[\s\S]*?\*\//g, '');
      expect(styleBody).not.toMatch(/\b\d+(?:\.\d+)?(?:px|em)\b/);
    }
  });
});
