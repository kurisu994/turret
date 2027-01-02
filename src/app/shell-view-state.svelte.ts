// 应用壳响应式视图状态容器（Svelte 5 Runes）：仅保管壳层 UI、对话框、历史选区与 AI 配置同步状态，不含业务控制逻辑或 IPC 副作用。
import { untrack } from 'svelte';
import type {
  BookmarkStoreSnapshot,
  CommitSummaryEntry,
  DiffBasis,
  RefTreeSnapshot,
  RemoteEntry,
  TagEntry,
} from '$lib/ipc';
import type { RemoteDialogRequest } from '../components/sidebar/remotes-model';
import type { TagDialogRequest } from '../components/sidebar/tags-model';
import type { VerticalSplitterKind } from '$stores/layout.svelte';
import { repoStore } from '$stores/repo.svelte';
import { undoStore } from '$stores/undo.svelte';
import type { DiffViewMode } from '../components/diff-viewer/diffViewerModel';
import type { BranchStartPointKind } from '../components/toolbar/Branch.types';
import type { ToolbarController } from '../components/toolbar/Toolbar.types';
import type { AppAiConfigState } from './ai-config';
import type {
  BookmarkCloneRequest,
  CloneCloseCoordinator,
} from './bookmark-clone-workflow';
import type { BranchOpDialogState } from './branch-dialog-model';
import {
  formatShellNoticePlainText,
  inferShellNoticeFromText,
  type ShellNoticeInput,
  type ShellNoticePayload,
} from './branch-operation-feedback';
import {
  captureRevertAbortBaseline,
  type RevertAbortConfirmationBaseline,
} from './history-operations';
import type { PendingManualRefresh } from './repo-snapshot-controller';
import { haveRemotesAuthorityChanged } from './remotes-tags-loader';
import type { AppliedRepoMeta } from './snapshot-sync-controller';
import type {
  SettingsTab,
  ShellActiveView,
  ThemeMode,
} from './shell-constants';
import type { ExternalOpenWindowRegistry } from './window-registry';

/** 创建初始 AI 配置同步状态快照 */
export function createInitialAiConfigState(): AppAiConfigState {
  return {
    latestConfigVersion: 0,
    authoritativeWatermark: 0,
    authoritativeActiveVersion: null,
    confirmedConfigVersion: 0,
    confirmedBaseUrl: null,
    confirmedModel: null,
    bootstrapped: false,
    syncInFlight: false,
    syncError: null,
    recoveryBlocked: false,
    recoveryBlockReason: null,
    endpointBindingRequired: false,
    configConfirmed: false,
  };
}

/**
 * 主应用壳响应式状态容器：
 * - 将分散在 App.svelte 顶层的 `$state` 字段与轻量非响应式句柄聚合为强类型结构；
 * - 严格保持每个响应式字段由 Svelte 5 `$state` 驱动，不引入隐式副作用或跨层依赖。
 */
export class ShellViewState {
  // ── 视图、主题与布局 UI 态 ──
  themeMode = $state<ThemeMode>('auto');
  systemPrefersDark = $state<boolean>(false);
  activeView = $state<ShellActiveView>(
    repoStore.hasRepo ? 'working_copy' : 'bookmarks',
  );
  fileDragHovering = $state<boolean>(false);
  activeShellNotice = $state<string | null>(null);
  activeShellNoticeMeta = $state<ShellNoticePayload | null>(null);
  sidebarVisible = $state<boolean>(true);
  diffViewMode = $state<DiffViewMode>('unified');
  ignoreWhitespace = $state<boolean>(false);
  selectedFilePath = $state<string | null>(null);
  diffBasis = $state<DiffBasis>('Unstaged');
  activityOpen = $state<boolean>(false);
  activityStateTick = $state<number>(0);
  workspaceColumnsEl = $state<HTMLDivElement | null>(null);
  activeVerticalSplitter = $state<VerticalSplitterKind | null>(null);

  // ── 设置抽屉与仓库身份保存态 ──
  settingsOpen = $state<boolean>(false);
  settingsTab = $state<SettingsTab>('ai');
  repoIdentitySaving = $state<boolean>(false);

  // ── 书签、OpenQuickly、外部窗口映射与 Clone 请求态 ──
  openQuicklyOpen = $state<boolean>(false);
  openQuicklyGeneration = $state<number>(0);
  bookmarksSnapshot = $state<BookmarkStoreSnapshot | null>(null);
  /** 由主壳外部变更（如 Clone 完成后）单向推送给 Bookmarks 的最新快照，避免回流触发多余重置 */
  externalBookmarksSnapshot = $state<BookmarkStoreSnapshot | null>(null);
  externalOpenWindowRegistry = $state<ExternalOpenWindowRegistry>({
    windowsByRepoId: {},
    pathsByRepoId: {},
  });
  pendingCloneRequest = $state<BookmarkCloneRequest | null>(null);

  // ── 引用树、历史选区与分支对话框态 ──
  repoRefs = $state<RefTreeSnapshot | null>(null);
  historyRefName = $state<string | null>(null);
  selectedCommitOid = $state<string | null>(null);
  historyRefreshSeq = $state<number>(0);
  branchCreateDialogOpen = $state<boolean>(false);
  branchCreateOpenToken = $state<number>(0);
  branchCreateDialogRepoId = $state<string | null>(null);
  branchCreateDialogGeneration = $state<number>(0);
  branchDefaultStartPoint = $state<string | null>(null);
  branchDefaultStartPointKind = $state<BranchStartPointKind>('auto');
  branchDefaultName = $state<string | null>(null);
  branchDefaultTrackUpstream = $state<boolean>(false);
  branchDefaultUpstreamLabel = $state<string | null>(null);
  branchOpDialog = $state<BranchOpDialogState | null>(null);
  hunkDiscardDialogOpen = $state<boolean>(false);
  fileDiscardDialogOpen = $state<boolean>(false);

  // ── M1.2 Wave 3B（Stash / Revert / Reset / Force-Push with Lease）视图与对话框态 ──
  stashRefreshSeq = $state<number>(0);
  stashSaveDialogOpen = $state<boolean>(false);
  stashSaveOpenToken = $state<number>(0);
  stashDropDialogOpen = $state<boolean>(false);
  revertDialogTarget = $state<CommitSummaryEntry | null>(null);
  revertDialogOpenToken = $state<number>(0);
  resetDialogTarget = $state<CommitSummaryEntry | null>(null);
  resetDialogOpenToken = $state<number>(0);
  revertAbortDialogOpen = $state<boolean>(false);
  revertAbortOpenToken = $state<number>(0);
  revertAbortBaseline = $state<RevertAbortConfirmationBaseline | null>(null);
  forcePushDialogOpen = $state<boolean>(false);
  forcePushOpenToken = $state<number>(0);

  // ── M1.2 Wave 4B（Remotes 12D.3 / Tags 12E.2）只读元数据与模态对话框态 ──
  private _repoRemotesRepoId = $state<string | null>(null);
  private _repoRemotes = $state<readonly RemoteEntry[] | null>(null);
  /** 权威远端列表变化单调代次：每次归属仓库变化、权威列表变为 null 或远端配置/指纹变化均严格递增（防 A->B->A 翻转绕过，W4B-R1-P1-03） */
  repoRemotesRevision = $state<number>(0);
  repoRemotesStateVersion = $state<number | null>(null);
  repoRemotesLoading = $state<boolean>(false);
  repoRemotesError = $state<string | null>(null);

  /** 当前权威远端列表所属仓库 ID（仓库切换时同步递增远端变化代次） */
  get repoRemotesRepoId(): string | null {
    return this._repoRemotesRepoId;
  }

  set repoRemotesRepoId(next: string | null) {
    const prev = untrack(() => this._repoRemotesRepoId);
    if (prev !== next) {
      this.repoRemotesRevision = untrack(() => this.repoRemotesRevision) + 1;
    }
    this._repoRemotesRepoId = next;
  }

  /** 当前活跃仓库的权威远端配置列表（内容/指纹变更或失效为 null 时同步推进单调代次） */
  get repoRemotes(): readonly RemoteEntry[] | null {
    return this._repoRemotes;
  }

  set repoRemotes(next: readonly RemoteEntry[] | null) {
    const prev = untrack(() => this._repoRemotes);
    if (haveRemotesAuthorityChanged(prev, next)) {
      this.repoRemotesRevision = untrack(() => this.repoRemotesRevision) + 1;
    }
    this._repoRemotes = next;
  }
  repoTagsRepoId = $state<string | null>(null);
  repoTags = $state<readonly TagEntry[] | null>(null);
  repoTagsStateVersion = $state<number | null>(null);
  repoTagsLoading = $state<boolean>(false);
  repoTagsError = $state<string | null>(null);
  repoTagsVerifySignatures = $state<boolean>(false);
  remoteDialog = $state<RemoteDialogRequest | null>(null);
  remoteDialogOpenToken = $state<number>(0);
  tagDialog = $state<TagDialogRequest | null>(null);
  tagDialogOpenToken = $state<number>(0);

  // ── AI 后端配置同步单调确认版本号与恢复阻断态 ──
  aiConfigState = $state<AppAiConfigState>(createInitialAiConfigState());

  // ── 非响应式瞬态运行句柄（不驱动模板重渲染） ──
  isShellMounted = false;
  private shellNoticeSeq = 0;
  private wave3DialogTokenSeq = 0;
  lastAppliedRepoMeta: AppliedRepoMeta | null = null;
  activeToolbarController: ToolbarController | null = null;
  activeCloneCloseCoordinator: CloneCloseCoordinator | null = null;
  pendingManualRefresh: PendingManualRefresh | null = null;
  lastObservedBusyRepoId: string | null | undefined = undefined;
  lastObservedSelectionGeneration: number | undefined = undefined;

  /** 集中清理新建分支对话框的全部受控状态并作废当前打开令牌，杜绝跨仓或重复打开时的状态泄漏（P1-04 / P1-05） */
  resetBranchCreateDialogState(): void {
    const hasDirtyDialogState =
      this.branchCreateDialogOpen ||
      this.branchCreateDialogRepoId !== null ||
      this.branchCreateDialogGeneration !== 0 ||
      this.branchDefaultStartPoint !== null ||
      this.branchDefaultStartPointKind !== 'auto' ||
      this.branchDefaultName !== null ||
      this.branchDefaultTrackUpstream ||
      this.branchDefaultUpstreamLabel !== null;
    if (!hasDirtyDialogState) {
      return;
    }
    this.branchCreateOpenToken += 1;
    this.branchCreateDialogOpen = false;
    this.branchCreateDialogRepoId = null;
    this.branchCreateDialogGeneration = 0;
    this.branchDefaultStartPoint = null;
    this.branchDefaultStartPointKind = 'auto';
    this.branchDefaultName = null;
    this.branchDefaultTrackUpstream = false;
    this.branchDefaultUpstreamLabel = null;
  }

  /** 以完整显式参数初始化并打开新建分支对话框，分配唯一打开令牌并绑定当前仓库与代次（P1-01 / P1-04 / P1-05） */
  openBranchCreateDialogState(params: {
    repoId: string;
    generation: number;
    startPoint: string | null;
    startPointKind: BranchStartPointKind;
    defaultName: string | null;
    trackUpstream: boolean;
    upstreamLabel: string | null;
  }): number {
    this.branchCreateOpenToken += 1;
    const token = this.branchCreateOpenToken;
    this.branchCreateDialogRepoId = params.repoId;
    this.branchCreateDialogGeneration = params.generation;
    this.branchDefaultStartPoint = params.startPoint;
    this.branchDefaultStartPointKind = params.startPointKind;
    this.branchDefaultName = params.defaultName;
    this.branchDefaultTrackUpstream = params.trackUpstream;
    this.branchDefaultUpstreamLabel = params.upstreamLabel;
    this.branchCreateDialogOpen = true;
    return token;
  }

  /** 统一写入或清空主壳通知（以结构化对象和唯一递增标识为主来源，并同步维护完整保留原路径的纯文本兼容字段，P2-10） */
  setShellNotice(notice: ShellNoticeInput): void {
    if (notice === null) {
      this.activeShellNotice = null;
      this.activeShellNoticeMeta = null;
      return;
    }
    if (typeof notice === 'string') {
      if (notice.trim().length === 0) {
        this.activeShellNotice = null;
        this.activeShellNoticeMeta = null;
        return;
      }
      this.shellNoticeSeq += 1;
      const inferred = inferShellNoticeFromText(notice);
      this.activeShellNotice = notice;
      this.activeShellNoticeMeta = {
        ...inferred,
        id: this.shellNoticeSeq,
      };
      return;
    }
    if (notice.message.trim().length === 0) {
      this.activeShellNotice = null;
      this.activeShellNoticeMeta = null;
      return;
    }
    this.shellNoticeSeq += 1;
    const structured: ShellNoticePayload = {
      ...notice,
      id: notice.id ?? this.shellNoticeSeq,
    };
    this.activeShellNotice = formatShellNoticePlainText(structured);
    this.activeShellNoticeMeta = structured;
  }

  /**
   * 仅当当前顶部通知归属指定仓库与会话代次的同步操作时才予以清理（P1-01 / P1-02）：
   * - 用于有效非快进拒推到达后移除同一仓库/会话残留的上一次 Push 成功、普通 Push 失败或 Pull 成功等旧同步通知；
   * - 也支持按 operationKinds / levels 仅清理旧绿色 Push 成功通知（如 Push 在途换分支后拒推不再挂到新分支，但旧 Push 成功条仍应撤销）；
   * - 期间产生的非同步业务通知（如分支、设置、AI、书签通知）或跨仓/跨代次通知一律保留不被误清。
   */
  clearSyncNoticeForSession(params: {
    repoId: string;
    selectionGeneration: number;
    excludeOperationId?: string;
    operationKinds?: readonly ('fetch' | 'pull' | 'push')[];
    levels?: readonly ShellNoticePayload['level'][];
  }): boolean {
    const meta = this.activeShellNoticeMeta;
    const origin = meta?.origin ?? null;
    if (
      meta === null ||
      origin === null ||
      origin.domain !== 'sync' ||
      origin.repoId !== params.repoId ||
      origin.selectionGeneration !== params.selectionGeneration
    ) {
      return false;
    }
    if (
      params.excludeOperationId !== undefined &&
      origin.operationId === params.excludeOperationId
    ) {
      return false;
    }
    if (
      params.operationKinds !== undefined &&
      !params.operationKinds.includes(origin.operationKind)
    ) {
      return false;
    }
    if (
      params.levels !== undefined &&
      !params.levels.includes(meta.level)
    ) {
      return false;
    }
    this.setShellNotice(null);
    return true;
  }

  /** 打开 Save Stash 对话框并分配唯一打开令牌，隔离迟到关闭回调（W3B-R1-P1-08） */
  openStashSaveDialog(): number {
    const nextToken = ++this.wave3DialogTokenSeq;
    this.stashSaveOpenToken = nextToken;
    this.stashSaveDialogOpen = true;
    return nextToken;
  }

  /** 按打开令牌安全关闭 Save Stash 对话框（旧令牌迟到回调静默忽略） */
  closeStashSaveDialog(expectedToken?: number): void {
    if (expectedToken !== undefined && expectedToken !== this.stashSaveOpenToken) {
      return;
    }
    this.stashSaveOpenToken = ++this.wave3DialogTokenSeq;
    this.stashSaveDialogOpen = false;
  }

  /** 打开 Revert 对话框并分配唯一打开令牌 */
  openRevertDialog(entry: CommitSummaryEntry): number {
    const nextToken = ++this.wave3DialogTokenSeq;
    this.revertDialogOpenToken = nextToken;
    this.revertDialogTarget = entry;
    return nextToken;
  }

  /** 按打开令牌安全关闭 Revert 对话框 */
  closeRevertDialog(expectedToken?: number): void {
    if (expectedToken !== undefined && expectedToken !== this.revertDialogOpenToken) {
      return;
    }
    this.revertDialogOpenToken = ++this.wave3DialogTokenSeq;
    this.revertDialogTarget = null;
  }

  /** 打开 Reset 对话框并分配唯一打开令牌 */
  openResetDialog(entry: CommitSummaryEntry): number {
    const nextToken = ++this.wave3DialogTokenSeq;
    this.resetDialogOpenToken = nextToken;
    this.resetDialogTarget = entry;
    return nextToken;
  }

  /** 按打开令牌安全关闭 Reset 对话框 */
  closeResetDialog(expectedToken?: number): void {
    if (expectedToken !== undefined && expectedToken !== this.resetDialogOpenToken) {
      return;
    }
    this.resetDialogOpenToken = ++this.wave3DialogTokenSeq;
    this.resetDialogTarget = null;
  }

  /** 打开中止 Revert 确认框并冻结当前进行中的 Revert 流程身份与快照基线（不在 Reverting 时拒绝打开，W3B-R2-P1-03） */
  openRevertAbortDialog(
    explicitBaseline?: RevertAbortConfirmationBaseline | null,
  ): number {
    const resolvedBaseline =
      explicitBaseline !== undefined
        ? explicitBaseline
        : captureRevertAbortBaseline(
            repoStore.snapshot,
            repoStore.selectionGeneration,
          );
    if (resolvedBaseline === null) {
      return 0;
    }
    const nextToken = ++this.wave3DialogTokenSeq;
    this.revertAbortOpenToken = nextToken;
    this.revertAbortBaseline = resolvedBaseline;
    this.revertAbortDialogOpen = true;
    return nextToken;
  }

  /** 按打开令牌安全关闭中止 Revert 确认框并清空冻结基线 */
  closeRevertAbortDialog(expectedToken?: number): void {
    if (expectedToken !== undefined && expectedToken !== this.revertAbortOpenToken) {
      return;
    }
    this.revertAbortOpenToken = ++this.wave3DialogTokenSeq;
    this.revertAbortDialogOpen = false;
    this.revertAbortBaseline = null;
  }

  /** 打开安全 Force-Push with Lease 对话框并分配唯一打开令牌 */
  openForcePushDialog(): number {
    const nextToken = ++this.wave3DialogTokenSeq;
    this.forcePushOpenToken = nextToken;
    this.forcePushDialogOpen = true;
    return nextToken;
  }

  /** 按打开令牌安全关闭安全 Force-Push with Lease 对话框 */
  closeForcePushDialog(expectedToken?: number): void {
    if (expectedToken !== undefined && expectedToken !== this.forcePushOpenToken) {
      return;
    }
    this.forcePushOpenToken = ++this.wave3DialogTokenSeq;
    this.forcePushDialogOpen = false;
  }

  /** 切仓或会话代次变更时统一清理 Wave 3B 全部弹窗状态并推进打开令牌（无脏状态时短路零写入，纯写入不读响应式 getter 防效应自依赖） */
  resetWave3Dialogs(): void {
    const hasDirtyWave3Dialog =
      this.stashSaveDialogOpen ||
      this.stashDropDialogOpen ||
      this.revertDialogTarget !== null ||
      this.resetDialogTarget !== null ||
      this.revertAbortDialogOpen ||
      this.revertAbortBaseline !== null ||
      this.forcePushDialogOpen;
    if (!hasDirtyWave3Dialog) {
      return;
    }
    const nextToken = ++this.wave3DialogTokenSeq;
    this.stashSaveOpenToken = nextToken;
    this.stashSaveDialogOpen = false;
    this.stashDropDialogOpen = false;
    this.revertDialogOpenToken = nextToken;
    this.revertDialogTarget = null;
    this.resetDialogOpenToken = nextToken;
    this.resetDialogTarget = null;
    this.revertAbortOpenToken = nextToken;
    this.revertAbortDialogOpen = false;
    this.revertAbortBaseline = null;
    this.forcePushOpenToken = nextToken;
    this.forcePushDialogOpen = false;
  }

  /** 打开远端管理对话框并分配唯一打开令牌（12D.3） */
  openRemoteDialog(request: RemoteDialogRequest): number {
    const nextToken = ++this.wave3DialogTokenSeq;
    this.remoteDialogOpenToken = nextToken;
    this.remoteDialog = request;
    return nextToken;
  }

  /** 按打开令牌安全关闭远端管理对话框 */
  closeRemoteDialog(expectedToken?: number): void {
    if (expectedToken !== undefined && expectedToken !== this.remoteDialogOpenToken) {
      return;
    }
    this.remoteDialogOpenToken = ++this.wave3DialogTokenSeq;
    this.remoteDialog = null;
  }

  /** 打开标签管理对话框并分配唯一打开令牌（12E.2） */
  openTagDialog(request: TagDialogRequest): number {
    const nextToken = ++this.wave3DialogTokenSeq;
    this.tagDialogOpenToken = nextToken;
    this.tagDialog = request;
    return nextToken;
  }

  /** 按打开令牌安全关闭标签管理对话框 */
  closeTagDialog(expectedToken?: number): void {
    if (expectedToken !== undefined && expectedToken !== this.tagDialogOpenToken) {
      return;
    }
    this.tagDialogOpenToken = ++this.wave3DialogTokenSeq;
    this.tagDialog = null;
  }

  /** 切仓或会话代次变更时统一清理 Wave 4B Remotes / Tags 弹窗状态并推进打开令牌 */
  resetWave4Dialogs(): void {
    if (this.remoteDialog === null && this.tagDialog === null) {
      return;
    }
    const nextToken = ++this.wave3DialogTokenSeq;
    this.remoteDialogOpenToken = nextToken;
    this.remoteDialog = null;
    this.tagDialogOpenToken = nextToken;
    this.tagDialog = null;
  }

  /** 判断当前是否存在 Wave 4B（Remotes / Tags）模态对话框处于打开态 */
  isWave4ModalOpen(): boolean {
    return this.remoteDialog !== null || this.tagDialog !== null;
  }

  /** 判断当前是否存在工作副本危险确认模态（Hunk 丢弃或文件丢弃确认框）处于打开态 */
  isWorkingCopyDiscardModalOpen(): boolean {
    return this.hunkDiscardDialogOpen || this.fileDiscardDialogOpen;
  }

  /** 判断当前是否存在 Wave 3B 高危确认模态（Stash / Revert / Reset / Abort / Force-Push）处于打开态（W3B-R2-P1-02） */
  isWave3DangerousModalOpen(): boolean {
    return (
      this.stashSaveDialogOpen ||
      this.stashDropDialogOpen ||
      this.revertDialogTarget !== null ||
      this.resetDialogTarget !== null ||
      this.revertAbortDialogOpen ||
      this.forcePushDialogOpen
    );
  }

  /** 判断当前是否存在阻断普通远端同步（Fetch / Pull / Push）的危险确认模态（含工作副本丢弃、Wave 3B/4B 模态、撤销预览与 New Branch 模态） */
  isSyncBlockingModalOpen(): boolean {
    return (
      this.isWorkingCopyDiscardModalOpen() ||
      this.isWave3DangerousModalOpen() ||
      this.isWave4ModalOpen() ||
      this.branchCreateDialogOpen ||
      undoStore.previewOpen
    );
  }

  /** 判断当前是否存在打开的模态对话框（供全局快捷键与焦点系统抑制底层工作区热键，含 20C.3 撤销预览对话框） */
  isModalOpen(): boolean {
    return (
      this.openQuicklyOpen ||
      this.pendingCloneRequest !== null ||
      this.branchCreateDialogOpen ||
      this.branchOpDialog !== null ||
      this.hunkDiscardDialogOpen ||
      this.fileDiscardDialogOpen ||
      this.stashSaveDialogOpen ||
      this.stashDropDialogOpen ||
      this.revertDialogTarget !== null ||
      this.resetDialogTarget !== null ||
      this.revertAbortDialogOpen ||
      this.forcePushDialogOpen ||
      this.remoteDialog !== null ||
      this.tagDialog !== null ||
      undoStore.previewOpen
    );
  }

  /** 在每一次异步 await 返回后重验组件挂载、活跃仓库与会话代次，拦截切仓迟到结果（C-R1-P1-09） */
  isSameActiveRepoSession(targetRepoId: string, capturedGen: number): boolean {
    return (
      this.isShellMounted &&
      repoStore.activeRepoId === targetRepoId &&
      repoStore.selectionGeneration === capturedGen
    );
  }
}

/** 创建应用壳响应式状态实例 */
export function createShellViewState(): ShellViewState {
  return new ShellViewState();
}
