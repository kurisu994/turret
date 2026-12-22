<script module lang="ts">
  // Open Quickly 快速切换仓库纯检索算法、键盘导航状态机、快捷键判定与焦点恢复辅助（供 OpenQuickly.svelte 与单元测试共用）
  import {
    getIpcTransportAdapter,
    isTauriRuntime,
    normalizeCommandError,
    type CommandError,
  } from '$lib/ipc';
  import {
    bookmarksList,
    windowFocusOrOpenRepo,
    type BookmarkEntry,
    type BookmarkFolder,
    type BookmarkStoreSnapshot,
    type RecentRepoEntry,
    type WindowFocusRequest,
    type WindowFocusResponse,
  } from '$lib/ipc_m11';

  /** Open Quickly 候选项来源类型 */
  export type OpenQuicklyCandidateKind = 'bookmark' | 'recent' | 'direct_path';

  /** Open Quickly 模糊匹配命中的字段类别 */
  export type OpenQuicklyMatchField = 'name' | 'path' | 'branch' | 'direct';

  /** Open Quickly 单条可选择候选仓库 */
  export interface OpenQuicklyCandidate {
    id: string;
    kind: OpenQuicklyCandidateKind;
    title: string;
    worktreePath: string;
    canonicalGitDirPath: string | null;
    repoId: string | null;
    branchLabel: string | null;
    folderName: string | null;
    dirty: boolean;
    ahead: number;
    behind: number;
    diverged: boolean;
    /** 当前仓库是否已在某个窗口打开（重开同仓仅聚焦原窗） */
    isOpen: boolean;
    openWindowLabel: string | null;
    lastOpenedAtMs: number | null;
    score: number;
    matchedFields: readonly OpenQuicklyMatchField[];
  }

  /** Open Quickly 触发打开/聚焦窗口的结构化结果 */
  export interface OpenQuicklyOpenResult {
    ok: boolean;
    candidate: OpenQuicklyCandidate;
    response: WindowFocusResponse | null;
    /** 是否命中已有窗口并仅聚焦原窗（outcome === 'FocusedExisting'） */
    focusedExistingWindow: boolean;
    /** 是否新开了独立仓库窗口（outcome === 'OpenedNew'） */
    openedNewWindow: boolean;
    /** 是否因并发打开被保留位合并（outcome === 'ReservedConcurrent'） */
    reservedConcurrent: boolean;
    error: CommandError | null;
  }

  /** 与浏览器 KeyboardEvent 兼容的轻量键盘事件输入接口 */
  export interface OpenQuicklyKeyEventLike {
    key: string;
    code?: string;
    metaKey?: boolean;
    ctrlKey?: boolean;
    altKey?: boolean;
    shiftKey?: boolean;
    repeat?: boolean;
    defaultPrevented?: boolean;
    preventDefault?: () => void;
    stopPropagation?: () => void;
  }

  /** Open Quickly 全局唤起快捷键匹配选项 */
  export interface OpenQuicklyShortcutOptions {
    platform?: 'macos' | 'windows' | 'linux';
    /** 在 Windows 平台是否额外允许官方 Tower 的 Ctrl+O 键位（默认在 platform === 'windows' 时启用） */
    allowWindowsCtrlO?: boolean;
  }

  /** Open Quickly 键盘导航裁决动作 */
  export type OpenQuicklyKeyAction =
    | { type: 'move'; nextIndex: number }
    | { type: 'confirm'; candidate: OpenQuicklyCandidate | null }
    | { type: 'close' }
    | { type: 'none' };

  /** 可恢复焦点的目标元素抽象 */
  export interface OpenQuicklyFocusableTarget {
    focus(): void;
  }

  /** 模糊搜索候选列表构建入参 */
  export interface OpenQuicklySearchInput {
    query: string;
    bookmarks: readonly BookmarkEntry[];
    recents: readonly RecentRepoEntry[];
    folders?: readonly BookmarkFolder[];
    activeRepoId?: string | null;
    activeWorktreePath?: string | null;
    openRepoIds?: readonly string[] | ReadonlySet<string>;
    openRepoPaths?: readonly string[] | ReadonlySet<string>;
    openWindowsByRepoId?: Readonly<Record<string, string>>;
    /** 宿主平台语义覆盖（用于区分 POSIX 反斜杠文件名字符与 Windows 路径分隔符） */
    platform?: 'macos' | 'windows' | 'linux';
  }

  /** OpenQuickly.svelte 对外公开的 Svelte 5 $props() 接口 */
  export interface OpenQuicklyProps {
    /** 受控模态面板开关状态 */
    open?: boolean;
    /** 可选传入的书签与最近仓库快照 */
    snapshot?: BookmarkStoreSnapshot | null;
    /** 可选直接传入书签列表（优先级高于 snapshot.bookmarks） */
    bookmarks?: readonly BookmarkEntry[];
    /** 可选直接传入最近打开仓库列表（优先级高于 snapshot.recents） */
    recents?: readonly RecentRepoEntry[];
    /** 可选直接传入文件夹列表（用于展示书签所属分组） */
    folders?: readonly BookmarkFolder[];
    /** 当前窗口活动的仓库 ID */
    activeRepoId?: string | null;
    /** 当前窗口活动仓库的工作区路径 */
    activeWorktreePath?: string | null;
    /** 所有已打开窗口的仓库 ID 集合 */
    openRepoIds?: readonly string[] | ReadonlySet<string>;
    /** 所有已打开窗口的规范工作区或 gitdir 路径集合 */
    openRepoPaths?: readonly string[] | ReadonlySet<string>;
    /** 已打开仓库 ID 到窗口标签的映射表 */
    openWindowsByRepoId?: Readonly<Record<string, string>>;
    /** 传递给 windowFocusOrOpenRepo 的偏好窗口标签（默认 null，让后端按规范路径聚焦原窗或新开） */
    preferredWindowLabel?: string | null;
    /** 面板打开时的初始检索词（通常供单测或外部预填） */
    initialQuery?: string;
    /** 控件 ID 前缀 */
    idPrefix?: string;
    /** 打开时若未传入受控书签数据，是否自动调用 listBookmarks 加载（默认 true） */
    autoLoadOnOpen?: boolean;
    /** 是否在 window 级监听 Cmd+Shift+O / Ctrl+Shift+O（App.svelte 统一走 actionsStore 路由时可设 false 避免双触发） */
    listenGlobalShortcut?: boolean;
    /** 快捷键平台覆盖（默认按宿主自动检测） */
    platform?: 'macos' | 'windows' | 'linux';
    /** 可选 IPC 依赖覆盖：加载书签与最近列表 */
    listBookmarks?: () => Promise<BookmarkStoreSnapshot>;
    /** 可选 IPC 依赖覆盖：聚焦已有窗口或打开仓库 */
    focusOrOpenRepo?: (
      request: WindowFocusRequest,
    ) => Promise<WindowFocusResponse>;
    /** 全局快捷键唤起面板时触发的回调（由父组件将 open 设为 true） */
    onRequestOpen?: () => void;
    /** 关闭面板回调（Escape / 点击遮罩 / 打开成功后调用） */
    onClose?: () => void;
    /** 每次激活刷新获得权威书签快照后的可选同步回调 */
    onSnapshotChange?: (snapshot: BookmarkStoreSnapshot) => void;
    /** 完成 windowFocusOrOpenRepo 打开或聚焦后的回调 */
    onOpenRepo?: (result: OpenQuicklyOpenResult) => void;
  }

  /** Open Quickly 执行器配置（供无头单测与组件内部共享调用） */
  export interface OpenQuicklyExecutorOptions {
    focusOrOpenRepo?: (
      request: WindowFocusRequest,
    ) => Promise<WindowFocusResponse>;
    preferredWindowLabel?: string | null;
    now?: () => number;
  }

  /** 检测当前宿主平台类型 */
  export function detectOpenQuicklyPlatform(): 'macos' | 'windows' | 'linux' {
    if (typeof navigator === 'undefined') {
      return 'macos';
    }
    const source = `${navigator.platform ?? ''} ${navigator.userAgent ?? ''}`;
    if (/Mac|iPhone|iPad|iPod/i.test(source)) {
      return 'macos';
    }
    if (/Win/i.test(source)) {
      return 'windows';
    }
    return 'linux';
  }

  /** 判断路径是否明确呈 Windows 盘符或 UNC 形态（盘符与 UNC 跨平台均按 Windows 分隔符语义归一化） */
  function isExplicitWindowsPath(rawPath: string): boolean {
    return /^[A-Za-z]:(?:[\\/]|$)/.test(rawPath) || rawPath.startsWith('\\\\');
  }

  /**
   * 按宿主路径语义归一化比较键（不改动传给后端的原始路径，绝不盲目 trim 破坏合法路径字符，R1-P1-16）：
   * - POSIX（macOS / Linux）下反斜杠 `\` 为合法文件名字符，绝不无条件替换为 `/`；
   * - 仅在 Windows 宿主或明确 Windows 路径形态（盘符 / UNC）下将 `\` 规范为 `/`；
   * - 保留根目录（`/`、`C:/`、`//`），仅剥除非根目录尾随目录分隔符。
   */
  export function normalizeOpenQuicklyPathKey(
    rawPath: string,
    platform?: 'macos' | 'windows' | 'linux',
  ): string {
    const resolvedPlatform = platform ?? detectOpenQuicklyPlatform();
    const treatBackslashAsSeparator =
      resolvedPlatform === 'windows' || isExplicitWindowsPath(rawPath);

    if (treatBackslashAsSeparator) {
      let replaced = rawPath.replace(/\\/g, '/');
      if (/^[a-z]:/.test(replaced)) {
        replaced = `${replaced[0].toUpperCase()}${replaced.slice(1)}`;
      }
      if (replaced === '/' || replaced === '//' || /^[A-Z]:\/$/.test(replaced)) {
        return replaced;
      }
      if (/^\/+$/.test(replaced)) {
        return '/';
      }
      return replaced.replace(/\/+$/, '');
    }

    if (/^\/+$/.test(rawPath)) {
      return '/';
    }
    return rawPath.replace(/\/+$/, '');
  }

  function formatBranchShortName(headRef: string | null): string | null {
    if (headRef === null) {
      return null;
    }
    const trimmed = headRef.trim();
    if (trimmed.length === 0) {
      return null;
    }
    if (trimmed.startsWith('refs/heads/')) {
      return trimmed.slice('refs/heads/'.length);
    }
    if (trimmed.startsWith('refs/remotes/')) {
      return trimmed.slice('refs/remotes/'.length);
    }
    if (trimmed.startsWith('refs/tags/')) {
      return trimmed.slice('refs/tags/'.length);
    }
    return trimmed;
  }

  function derivePathTitle(
    rawPath: string,
    platform?: 'macos' | 'windows' | 'linux',
  ): string {
    if (rawPath.trim().length === 0) {
      return 'Repository';
    }
    const normalized = normalizeOpenQuicklyPathKey(rawPath, platform);
    if (normalized.length === 0) {
      return 'Repository';
    }
    const parts = normalized.split('/').filter((segment) => segment.length > 0);
    return parts[parts.length - 1] ?? normalized;
  }

  function containsControlChar(value: string): boolean {
    for (let i = 0; i < value.length; i += 1) {
      const code = value.charCodeAt(i);
      if (code <= 0x1f || code === 0x7f) {
        return true;
      }
    }
    return false;
  }

  function sanitizeOpenQuicklyError(error: CommandError): CommandError {
    const redactedMessage = error.message
      .replace(/([a-zA-Z][a-zA-Z0-9+.-]*:\/\/[^/\s:@]+):[^@\s/]+@/g, '$1:***@')
      .replace(/\b(Bearer\s+)[A-Za-z0-9._~+/=-]{8,}/gi, '$1***');
    if (redactedMessage === error.message) {
      return error;
    }
    return {
      ...error,
      message: redactedMessage,
    };
  }

  /** 判断字符位置是否位于词首或路径分隔边界 */
  function isBoundaryIndex(text: string, index: number): boolean {
    if (index === 0) {
      return true;
    }
    const prev = text[index - 1];
    return (
      prev === '/' ||
      prev === '\\' ||
      prev === '-' ||
      prev === '_' ||
      prev === '.' ||
      prev === ' '
    );
  }

  /**
   * 计算实时模糊检索得分（不区分大小写）：
   * - 精确匹配 > 前缀匹配 > 词边界连续子串 > 普通连续子串 > 顺序子序列模糊匹配；
   * - 返回 0 表示不匹配。
   */
  export function computeFuzzyMatchScore(query: string, target: string): number {
    const q = query.trim().toLowerCase();
    if (q.length === 0) {
      return 1;
    }
    const t = target.trim().toLowerCase();
    if (t.length === 0) {
      return 0;
    }

    if (t === q) {
      return 1000;
    }
    if (t.startsWith(q)) {
      return 840 - Math.min(120, t.length - q.length);
    }

    const subIdx = t.indexOf(q);
    if (subIdx !== -1) {
      const boundaryBonus = isBoundaryIndex(t, subIdx) ? 160 : 0;
      return 520 + boundaryBonus - Math.min(160, subIdx * 2);
    }

    // 顺序子序列模糊匹配：连续命中与词边界命中获得加分
    let qi = 0;
    let score = 0;
    let consecutive = 0;
    let firstMatchIdx = -1;

    for (let ti = 0; ti < t.length && qi < q.length; ti += 1) {
      if (t[ti] === q[qi]) {
        if (firstMatchIdx === -1) {
          firstMatchIdx = ti;
        }
        consecutive += 1;
        score += 18 + consecutive * 10 + (isBoundaryIndex(t, ti) ? 24 : 0);
        qi += 1;
      } else {
        consecutive = 0;
      }
    }

    if (qi !== q.length) {
      return 0;
    }

    const spanPenalty = Math.min(120, Math.max(0, t.length - q.length));
    const startPenalty = Math.min(60, Math.max(0, firstMatchIdx));
    return Math.max(10, score - spanPenalty - startPenalty);
  }

  /** 判断输入是否明确为直接文件系统路径（绝对路径、~、./、../、Windows 盘符或 UNC，不盲目 trim） */
  export function isExplicitDirectRepoPath(
    rawQuery: string,
    platform?: 'macos' | 'windows' | 'linux',
  ): boolean {
    if (
      rawQuery.length === 0 ||
      rawQuery.trim().length === 0 ||
      containsControlChar(rawQuery)
    ) {
      return false;
    }
    const resolvedPlatform = platform ?? detectOpenQuicklyPlatform();
    if (
      rawQuery.startsWith('/') ||
      rawQuery.startsWith('~/') ||
      rawQuery === '~' ||
      rawQuery.startsWith('./') ||
      rawQuery.startsWith('../') ||
      /^[A-Za-z]:[\\/]/.test(rawQuery) ||
      rawQuery.startsWith('\\\\')
    ) {
      return true;
    }
    if (
      resolvedPlatform === 'windows' &&
      (rawQuery.startsWith('.\\') ||
        rawQuery.startsWith('..\\') ||
        rawQuery.startsWith('~\\'))
    ) {
      return true;
    }
    return false;
  }

  /** 判断输入检索词是否形似本地文件系统路径（按宿主语义区分 POSIX 反斜杠与 Windows 分隔符，不盲目 trim） */
  export function isLikelyDirectRepoPath(
    rawQuery: string,
    platform?: 'macos' | 'windows' | 'linux',
  ): boolean {
    if (
      rawQuery.length === 0 ||
      rawQuery.trim().length === 0 ||
      containsControlChar(rawQuery)
    ) {
      return false;
    }
    const resolvedPlatform = platform ?? detectOpenQuicklyPlatform();
    if (isExplicitDirectRepoPath(rawQuery, resolvedPlatform)) {
      return true;
    }
    if (rawQuery.includes('/')) {
      return true;
    }
    if (resolvedPlatform === 'windows' && rawQuery.includes('\\')) {
      return true;
    }
    return false;
  }

  /** 判断给定键盘事件是否为 Open Quickly 唤起快捷键（Cmd+Shift+O / Ctrl+Shift+O，Windows 同时支持官方 Ctrl+O） */
  export function isOpenQuicklyShortcut(
    event: OpenQuicklyKeyEventLike,
    options?: OpenQuicklyShortcutOptions,
  ): boolean {
    if (event.defaultPrevented || event.repeat) {
      return false;
    }
    if (event.altKey) {
      return false;
    }
    const isKeyO =
      event.code === 'KeyO' ||
      (typeof event.key === 'string' && event.key.toLowerCase() === 'o');
    if (!isKeyO) {
      return false;
    }

    const meta = event.metaKey === true;
    const ctrl = event.ctrlKey === true;
    const shift = event.shiftKey === true;

    // macOS Cmd+Shift+O 与跨平台 Ctrl+Shift+O 均支持唤起
    if (meta && shift && !ctrl) {
      return true;
    }
    if (ctrl && shift && !meta) {
      return true;
    }

    // 对齐官方 Tower Windows 快捷键 Ctrl+O（仅在 Windows 平台或显式启用时生效，绝不误截 macOS Cmd+O）
    const platform = options?.platform ?? detectOpenQuicklyPlatform();
    const allowWindowsCtrlO =
      options?.allowWindowsCtrlO ?? platform === 'windows';
    if (allowWindowsCtrlO && ctrl && !shift && !meta) {
      return true;
    }

    return false;
  }

  /** 循环计算候选列表的下一个高亮索引（供 ArrowUp / ArrowDown 循环连选使用） */
  export function wrapCandidateIndex(
    currentIndex: number,
    delta: number,
    count: number,
  ): number {
    if (count <= 0) {
      return -1;
    }
    if (currentIndex < 0 || currentIndex >= count) {
      return delta >= 0 ? 0 : count - 1;
    }
    return (((currentIndex + delta) % count) + count) % count;
  }

  /** 根据按键裁决 Open Quickly 面板内的导航、确认打开或 Escape 关闭意图 */
  export function resolveOpenQuicklyKeyAction(
    candidates: readonly OpenQuicklyCandidate[],
    activeIndex: number,
    event: OpenQuicklyKeyEventLike,
  ): OpenQuicklyKeyAction {
    if (event.key === 'Escape') {
      return { type: 'close' };
    }
    if (event.key === 'ArrowDown') {
      return {
        type: 'move',
        nextIndex: wrapCandidateIndex(activeIndex, 1, candidates.length),
      };
    }
    if (event.key === 'ArrowUp') {
      return {
        type: 'move',
        nextIndex: wrapCandidateIndex(activeIndex, -1, candidates.length),
      };
    }
    if (event.key === 'Home' && candidates.length > 0) {
      return { type: 'move', nextIndex: 0 };
    }
    if (event.key === 'End' && candidates.length > 0) {
      return { type: 'move', nextIndex: candidates.length - 1 };
    }
    if (event.key === 'Enter') {
      const candidate =
        activeIndex >= 0 && activeIndex < candidates.length
          ? candidates[activeIndex]
          : (candidates[0] ?? null);
      return { type: 'confirm', candidate };
    }
    return { type: 'none' };
  }

  /** 安全捕获拥有 focus() 方法的 DOM 元素，供 Escape/关闭后精准恢复焦点（零不安全类型强转） */
  export function captureRestoreFocusTarget(
    element: unknown,
  ): OpenQuicklyFocusableTarget | null {
    if (element === null || element === undefined || typeof element !== 'object') {
      return null;
    }
    const focusFn: unknown = Reflect.get(element, 'focus');
    if (typeof focusFn !== 'function') {
      return null;
    }
    return {
      focus() {
        Reflect.apply(focusFn, element, []);
      },
    };
  }

  function resolveCandidateOpenWindow(
    target: {
      repoId: string | null;
      worktreePath: string;
      canonicalGitDirPath: string | null;
    },
    input: OpenQuicklySearchInput,
    resolvedPlatform: 'macos' | 'windows' | 'linux',
  ): { isOpen: boolean; windowLabel: string | null } {
    const repoId = target.repoId?.trim() ?? '';
    const winMap = input.openWindowsByRepoId;

    if (repoId.length > 0) {
      if (winMap && Object.prototype.hasOwnProperty.call(winMap, repoId)) {
        const label = winMap[repoId];
        return {
          isOpen: true,
          windowLabel:
            typeof label === 'string' && label.trim().length > 0 ? label : null,
        };
      }
      if (input.activeRepoId && input.activeRepoId === repoId) {
        return { isOpen: true, windowLabel: null };
      }
      if (input.openRepoIds) {
        const idSet =
          input.openRepoIds instanceof Set
            ? input.openRepoIds
            : new Set<string>(input.openRepoIds);
        if (idSet.has(repoId)) {
          return { isOpen: true, windowLabel: null };
        }
      }
    }

    const keys = [
      normalizeOpenQuicklyPathKey(target.worktreePath, resolvedPlatform),
    ];
    if (target.canonicalGitDirPath && target.canonicalGitDirPath.trim().length > 0) {
      keys.push(
        normalizeOpenQuicklyPathKey(target.canonicalGitDirPath, resolvedPlatform),
      );
    }

    if (input.activeWorktreePath && input.activeWorktreePath.trim().length > 0) {
      const activeKey = normalizeOpenQuicklyPathKey(
        input.activeWorktreePath,
        resolvedPlatform,
      );
      if (keys.includes(activeKey)) {
        return { isOpen: true, windowLabel: null };
      }
    }

    if (input.openRepoPaths) {
      const openKeys = new Set<string>();
      for (const p of input.openRepoPaths) {
        if (p.trim().length > 0) {
          openKeys.add(normalizeOpenQuicklyPathKey(p, resolvedPlatform));
        }
      }
      for (const key of keys) {
        if (openKeys.has(key)) {
          return { isOpen: true, windowLabel: null };
        }
      }
    }

    return { isOpen: false, windowLabel: null };
  }

  /**
   * 合并书签与最近仓库并按检索词执行实时模糊检索（匹配别名、路径、分支），
   * 按宿主路径语义去重并确保精确路径或明确直接路径候选优先于模糊匹配结果（R1-P1-16）。
   */
  export function buildOpenQuicklyCandidates(
    input: OpenQuicklySearchInput,
  ): OpenQuicklyCandidate[] {
    const resolvedPlatform = input.platform ?? detectOpenQuicklyPlatform();
    const rawQuery = input.query;
    const trimmedQuery = rawQuery.trim();
    const hasQuery = trimmedQuery.length > 0;
    const queryIsLikelyPath =
      hasQuery &&
      !containsControlChar(rawQuery) &&
      isLikelyDirectRepoPath(rawQuery, resolvedPlatform);
    const queryIsExplicitPath =
      queryIsLikelyPath &&
      isExplicitDirectRepoPath(rawQuery, resolvedPlatform);
    const normalizedRawQueryPath = queryIsLikelyPath
      ? normalizeOpenQuicklyPathKey(rawQuery, resolvedPlatform)
      : null;

    const folderNameById = new Map<string, string>();
    for (const folder of input.folders ?? []) {
      folderNameById.set(folder.id, folder.name);
    }

    const recentByCanonicalKey = new Map<string, RecentRepoEntry>();
    for (const recent of input.recents) {
      const key = normalizeOpenQuicklyPathKey(
        recent.canonicalGitDirPath || recent.worktreePath,
        resolvedPlatform,
      );
      const existing = recentByCanonicalKey.get(key);
      if (!existing || recent.lastOpenedAtMs > existing.lastOpenedAtMs) {
        recentByCanonicalKey.set(key, recent);
      }
    }

    const seenKeys = new Set<string>();
    const results: OpenQuicklyCandidate[] = [];

    const sortedBookmarks = [...input.bookmarks].sort(
      (a, b) => a.sortOrder - b.sortOrder,
    );

    for (const bm of sortedBookmarks) {
      const key = normalizeOpenQuicklyPathKey(
        bm.canonicalGitDirPath || bm.worktreePath,
        resolvedPlatform,
      );
      if (seenKeys.has(key)) {
        continue;
      }
      seenKeys.add(key);

      const branchLabel = formatBranchShortName(bm.summary?.headRef ?? null);
      const rawHeadRef = bm.summary?.headRef ?? null;
      const recentMatch = recentByCanonicalKey.get(key) ?? null;
      const openStatus = resolveCandidateOpenWindow(
        {
          repoId: bm.summary?.repoId ?? null,
          worktreePath: bm.worktreePath,
          canonicalGitDirPath: bm.canonicalGitDirPath,
        },
        input,
        resolvedPlatform,
      );

      const bmWorktreeKey = normalizeOpenQuicklyPathKey(
        bm.worktreePath,
        resolvedPlatform,
      );
      const bmGitDirKey =
        bm.canonicalGitDirPath.length > 0
          ? normalizeOpenQuicklyPathKey(bm.canonicalGitDirPath, resolvedPlatform)
          : null;
      const isExactPathMatch =
        normalizedRawQueryPath !== null &&
        (bmWorktreeKey === normalizedRawQueryPath ||
          (bmGitDirKey !== null && bmGitDirKey === normalizedRawQueryPath));

      let score = 0;
      const matchedFields: OpenQuicklyMatchField[] = [];
      if (!hasQuery) {
        // 无搜索词时优先展示已打开窗口与书签（按 sortOrder 稳定排布）
        score = (openStatus.isOpen ? 400 : 200) - Math.min(150, bm.sortOrder);
      } else {
        const nameScore = computeFuzzyMatchScore(trimmedQuery, bm.name);
        const pathScore = computeFuzzyMatchScore(trimmedQuery, bm.worktreePath);
        const branchScoreShort = branchLabel
          ? computeFuzzyMatchScore(trimmedQuery, branchLabel)
          : 0;
        const branchScoreFull = rawHeadRef
          ? computeFuzzyMatchScore(trimmedQuery, rawHeadRef)
          : 0;
        const branchScore = Math.max(branchScoreShort, branchScoreFull);

        if (nameScore > 0) {
          matchedFields.push('name');
        }
        if (isExactPathMatch || pathScore > 0) {
          matchedFields.push('path');
        }
        if (branchScore > 0) {
          matchedFields.push('branch');
        }

        if (isExactPathMatch) {
          // 精确路径匹配严格高于任意模糊匹配与直接路径候选
          score = 3000 + (openStatus.isOpen ? 25 : 0);
        } else {
          const weighted = Math.max(
            nameScore > 0 ? nameScore + 120 : 0,
            branchScore > 0 ? branchScore + 60 : 0,
            pathScore,
          );
          if (weighted === 0) {
            continue;
          }
          score = weighted + (openStatus.isOpen ? 25 : 0);
        }
      }

      results.push({
        id: `bookmark:${bm.id}`,
        kind: 'bookmark',
        title: bm.name,
        worktreePath: bm.worktreePath,
        canonicalGitDirPath: bm.canonicalGitDirPath,
        repoId: bm.summary?.repoId ?? null,
        branchLabel,
        folderName:
          bm.folderId !== null ? (folderNameById.get(bm.folderId) ?? null) : null,
        dirty: bm.summary?.dirty ?? false,
        ahead: bm.summary?.ahead ?? 0,
        behind: bm.summary?.behind ?? 0,
        diverged: bm.summary?.diverged ?? false,
        isOpen: openStatus.isOpen,
        openWindowLabel: openStatus.windowLabel,
        lastOpenedAtMs: recentMatch?.lastOpenedAtMs ?? null,
        score,
        matchedFields,
      });
    }

    const sortedRecents = [...input.recents].sort(
      (a, b) => b.lastOpenedAtMs - a.lastOpenedAtMs,
    );

    for (let idx = 0; idx < sortedRecents.length; idx += 1) {
      const recent = sortedRecents[idx];
      const key = normalizeOpenQuicklyPathKey(
        recent.canonicalGitDirPath || recent.worktreePath,
        resolvedPlatform,
      );
      if (seenKeys.has(key)) {
        continue;
      }
      seenKeys.add(key);

      const openStatus = resolveCandidateOpenWindow(
        {
          repoId: null,
          worktreePath: recent.worktreePath,
          canonicalGitDirPath: recent.canonicalGitDirPath,
        },
        input,
        resolvedPlatform,
      );

      const recentWorktreeKey = normalizeOpenQuicklyPathKey(
        recent.worktreePath,
        resolvedPlatform,
      );
      const recentGitDirKey =
        recent.canonicalGitDirPath.length > 0
          ? normalizeOpenQuicklyPathKey(
              recent.canonicalGitDirPath,
              resolvedPlatform,
            )
          : null;
      const isExactPathMatch =
        normalizedRawQueryPath !== null &&
        (recentWorktreeKey === normalizedRawQueryPath ||
          (recentGitDirKey !== null &&
            recentGitDirKey === normalizedRawQueryPath));

      let score = 0;
      const matchedFields: OpenQuicklyMatchField[] = [];
      if (!hasQuery) {
        score = (openStatus.isOpen ? 350 : 120) - Math.min(100, idx);
      } else {
        const nameScore = computeFuzzyMatchScore(trimmedQuery, recent.displayName);
        const pathScore = computeFuzzyMatchScore(trimmedQuery, recent.worktreePath);
        if (nameScore > 0) {
          matchedFields.push('name');
        }
        if (isExactPathMatch || pathScore > 0) {
          matchedFields.push('path');
        }
        if (isExactPathMatch) {
          score = 2800 + (openStatus.isOpen ? 20 : 0);
        } else {
          const weighted = Math.max(
            nameScore > 0 ? nameScore + 90 : 0,
            pathScore,
          );
          if (weighted === 0) {
            continue;
          }
          score = weighted + (openStatus.isOpen ? 20 : 0);
        }
      }

      results.push({
        id: `recent:${key}`,
        kind: 'recent',
        title: recent.displayName,
        worktreePath: recent.worktreePath,
        canonicalGitDirPath: recent.canonicalGitDirPath,
        repoId: null,
        branchLabel: null,
        folderName: null,
        dirty: false,
        ahead: 0,
        behind: 0,
        diverged: false,
        isOpen: openStatus.isOpen,
        openWindowLabel: openStatus.windowLabel,
        lastOpenedAtMs: recent.lastOpenedAtMs,
        score,
        matchedFields,
      });
    }

    // 支持直接输入路径打开：排序前按宿主语义校验是否已有精确同路径候选，明确直接路径优先于模糊匹配结果（R1-P1-16）
    if (queryIsLikelyPath && normalizedRawQueryPath !== null) {
      const exactPathExists = results.some(
        (item) =>
          normalizeOpenQuicklyPathKey(item.worktreePath, resolvedPlatform) ===
            normalizedRawQueryPath ||
          (item.canonicalGitDirPath !== null &&
            item.canonicalGitDirPath.length > 0 &&
            normalizeOpenQuicklyPathKey(
              item.canonicalGitDirPath,
              resolvedPlatform,
            ) === normalizedRawQueryPath),
      );
      if (!exactPathExists) {
        const directOpenStatus = resolveCandidateOpenWindow(
          {
            repoId: null,
            worktreePath: rawQuery,
            canonicalGitDirPath: null,
          },
          input,
          resolvedPlatform,
        );
        results.push({
          id: `direct:${normalizedRawQueryPath}`,
          kind: 'direct_path',
          title: derivePathTitle(rawQuery, resolvedPlatform),
          worktreePath: rawQuery,
          canonicalGitDirPath: null,
          repoId: null,
          branchLabel: null,
          folderName: null,
          dirty: false,
          ahead: 0,
          behind: 0,
          diverged: false,
          isOpen: directOpenStatus.isOpen,
          openWindowLabel: directOpenStatus.windowLabel,
          lastOpenedAtMs: null,
          score: queryIsExplicitPath ? 2000 : 1,
          matchedFields: ['direct'],
        });
      }
    }

    const kindRank = (kind: OpenQuicklyCandidateKind): number =>
      kind === 'bookmark' ? 0 : kind === 'recent' ? 1 : 2;

    results.sort((a, b) => {
      if (b.score !== a.score) {
        return b.score - a.score;
      }
      if (a.isOpen !== b.isOpen) {
        return a.isOpen ? -1 : 1;
      }
      if (a.kind !== b.kind) {
        return kindRank(a.kind) - kindRank(b.kind);
      }
      const aTime = a.lastOpenedAtMs ?? 0;
      const bTime = b.lastOpenedAtMs ?? 0;
      if (bTime !== aTime) {
        return bTime - aTime;
      }
      return a.title.localeCompare(b.title);
    });

    return results;
  }

  let openQuicklyRequestSeq = 0;

  /**
   * 通过冻结 `windowFocusOrOpenRepo` 命令打开或聚焦选定候选项：
   * - 同仓已打开时仅聚焦已有原窗（`focusedExistingWindow: true`），不重复开窗、不写入假书签；
   * - 路径非法或控制字符输入在发 IPC 前即返回结构化 `InvalidInput` 错误。
   */
  export async function executeOpenQuicklyCandidate(
    candidate: OpenQuicklyCandidate,
    options: OpenQuicklyExecutorOptions = {},
  ): Promise<OpenQuicklyOpenResult> {
    const rawPath = candidate.worktreePath;
    if (rawPath.trim().length === 0 || containsControlChar(rawPath)) {
      const err: CommandError = {
        code: 'InvalidInput',
        message: '请输入有效的本地 Git 仓库路径（非空且不含控制字符）。',
        retryable: false,
        details: { field: 'path' },
      };
      return {
        ok: false,
        candidate,
        response: null,
        focusedExistingWindow: false,
        openedNewWindow: false,
        reservedConcurrent: false,
        error: err,
      };
    }

    const focusOrOpenFn = options.focusOrOpenRepo ?? windowFocusOrOpenRepo;
    const nowFn = options.now ?? (() => Date.now());
    openQuicklyRequestSeq += 1;
    const requestId = `open-quickly-${nowFn()}-${openQuicklyRequestSeq}`;

    try {
      const response = await focusOrOpenFn({
        path: rawPath,
        preferredWindowLabel: options.preferredWindowLabel ?? null,
        requestId,
      });
      return {
        ok: true,
        candidate,
        response,
        focusedExistingWindow: response.outcome === 'FocusedExisting',
        openedNewWindow: response.outcome === 'OpenedNew',
        reservedConcurrent: response.outcome === 'ReservedConcurrent',
        error: null,
      };
    } catch (err) {
      return {
        ok: false,
        candidate,
        response: null,
        focusedExistingWindow: false,
        openedNewWindow: false,
        reservedConcurrent: false,
        error: sanitizeOpenQuicklyError(normalizeCommandError(err)),
      };
    }
  }
</script>

<script lang="ts">
  // 模态快速切换仓库面板：支持 Cmd+Shift+O / Ctrl+Shift+O 唤起、模糊检索书签与最近仓库、直接路径打开、循环键盘导航与焦点恢复
  import { untrack } from 'svelte';

  let {
    open = false,
    snapshot = undefined,
    bookmarks = undefined,
    recents = undefined,
    folders = undefined,
    activeRepoId = null,
    activeWorktreePath = null,
    openRepoIds = undefined,
    openRepoPaths = undefined,
    openWindowsByRepoId = undefined,
    preferredWindowLabel = null,
    initialQuery = '',
    idPrefix = 'open-quickly',
    autoLoadOnOpen = true,
    listenGlobalShortcut = true,
    platform = undefined,
    listBookmarks = undefined,
    focusOrOpenRepo = undefined,
    onRequestOpen = undefined,
    onClose = undefined,
    onSnapshotChange = undefined,
    onOpenRepo = undefined,
  }: OpenQuicklyProps = $props();

  let query = $state<string>(untrack(() => initialQuery));
  let activeIndex = $state<number>(0);
  let loadingList = $state<boolean>(false);
  let submitting = $state<boolean>(false);
  let errorMessage = $state<string | null>(null);
  let loadedSnapshot = $state<BookmarkStoreSnapshot | null>(null);
  let preferLoadedSnapshot = $state<boolean>(false);
  let inputEl = $state<HTMLInputElement | null>(null);

  // 独立模式下记录经 Open Quickly 确认已打开/聚焦的窗口映射（外部传入权威映射时不叠加此本地缓存，且排除 ReservedConcurrent）
  let runtimeOpenRepoIds = $state<string[]>([]);
  let runtimeOpenPaths = $state<string[]>([]);
  let runtimeWindowsByRepoId = $state<Record<string, string>>({});

  let previousFocusTarget: OpenQuicklyFocusableTarget | null = null;
  let wasOpen = false;
  let openGeneration = 0;
  let submitGeneration = 0;
  let loadSeq = 0;
  let disposed = false;

  /** 作废当前面板代次的在途加载与提交请求，杜绝旧响应关闭或污染新打开的面板（R1-P2-02） */
  function invalidateActiveSession(): void {
    openGeneration += 1;
    submitGeneration += 1;
    loadSeq += 1;
    loadingList = false;
    submitting = false;
    errorMessage = null;
  }

  $effect(() => {
    disposed = false;
    return () => {
      disposed = true;
      invalidateActiveSession();
    };
  });

  // 外部受控 snapshot 切换为更新的对象引用时同步为即时过渡数据，待本次激活刷新返回权威快照后覆盖
  let lastExternalSnapshotRef: BookmarkStoreSnapshot | null | undefined =
    untrack(() => snapshot);
  $effect(() => {
    const ext = snapshot;
    if (ext !== lastExternalSnapshotRef) {
      lastExternalSnapshotRef = ext;
      if (ext !== undefined && ext !== null) {
        untrack(() => {
          preferLoadedSnapshot = false;
        });
      }
    }
  });

  const resolvedPlatform = $derived<'macos' | 'windows' | 'linux'>(
    platform ?? detectOpenQuicklyPlatform(),
  );

  const shortcutBadgeText = $derived<string>(
    resolvedPlatform === 'macos' ? 'Cmd+Shift+O' : 'Ctrl+Shift+O / Ctrl+O',
  );

  const activeSnapshot = $derived<BookmarkStoreSnapshot | null>(
    preferLoadedSnapshot
      ? (loadedSnapshot ?? snapshot ?? null)
      : (snapshot ?? loadedSnapshot ?? null),
  );

  const effectiveBookmarks = $derived<readonly BookmarkEntry[]>(
    bookmarks ?? activeSnapshot?.bookmarks ?? [],
  );

  const effectiveRecents = $derived<readonly RecentRepoEntry[]>(
    recents ?? activeSnapshot?.recents ?? [],
  );

  const effectiveFolders = $derived<readonly BookmarkFolder[]>(
    folders ?? activeSnapshot?.folders ?? [],
  );

  // 当父壳传入外部已打开窗口映射时以其为权威来源，避免关闭窗口后被旧 runtimeOpen* 累积污染（R1-P2-03）
  const hasExternalOpenWindowAuthority = $derived(
    openRepoIds !== undefined ||
      openRepoPaths !== undefined ||
      openWindowsByRepoId !== undefined,
  );

  const mergedOpenRepoIds = $derived.by<ReadonlySet<string>>(() => {
    const next = new Set<string>(
      hasExternalOpenWindowAuthority ? [] : runtimeOpenRepoIds,
    );
    if (activeRepoId && activeRepoId.trim().length > 0) {
      next.add(activeRepoId.trim());
    }
    if (openRepoIds) {
      for (const id of openRepoIds) {
        if (id.trim().length > 0) {
          next.add(id.trim());
        }
      }
    }
    if (openWindowsByRepoId) {
      for (const [id, label] of Object.entries(openWindowsByRepoId)) {
        if (id.trim().length > 0 && label.trim().length > 0) {
          next.add(id.trim());
        }
      }
    }
    return next;
  });

  const mergedOpenPaths = $derived.by<ReadonlySet<string>>(() => {
    const next = new Set<string>(
      hasExternalOpenWindowAuthority ? [] : runtimeOpenPaths,
    );
    if (activeWorktreePath && activeWorktreePath.trim().length > 0) {
      next.add(activeWorktreePath);
    }
    if (openRepoPaths) {
      for (const p of openRepoPaths) {
        if (p.trim().length > 0) {
          next.add(p);
        }
      }
    }
    return next;
  });

  const mergedWindowsByRepoId = $derived.by<Readonly<Record<string, string>>>(() =>
    hasExternalOpenWindowAuthority
      ? { ...(openWindowsByRepoId ?? {}) }
      : { ...runtimeWindowsByRepoId },
  );

  const candidates = $derived<OpenQuicklyCandidate[]>(
    buildOpenQuicklyCandidates({
      query,
      bookmarks: effectiveBookmarks,
      recents: effectiveRecents,
      folders: effectiveFolders,
      activeRepoId,
      activeWorktreePath,
      openRepoIds: mergedOpenRepoIds,
      openRepoPaths: mergedOpenPaths,
      openWindowsByRepoId: mergedWindowsByRepoId,
      platform: resolvedPlatform,
    }),
  );

  const clampedActiveIndex = $derived<number>(
    candidates.length === 0
      ? -1
      : activeIndex >= 0 && activeIndex < candidates.length
        ? activeIndex
        : 0,
  );

  const titleId = $derived(`${idPrefix}-title`);
  const inputId = $derived(`${idPrefix}-input`);
  const listboxId = $derived(`${idPrefix}-listbox`);
  const activeOptionId = $derived<string | undefined>(
    clampedActiveIndex >= 0 ? `${idPrefix}-option-${clampedActiveIndex}` : undefined,
  );

  function restorePreviousFocus(): void {
    const target = previousFocusTarget;
    previousFocusTarget = null;
    if (target !== null) {
      target.focus();
    }
  }

  function closePanel(shouldRestoreFocus = true): void {
    invalidateActiveSession();
    if (shouldRestoreFocus) {
      restorePreviousFocus();
    } else {
      previousFocusTarget = null;
    }
    onClose?.();
  }

  /** 每次面板打开激活时主动拉取权威书签与最近记录快照（即使外部已传初始 snapshot 也不跳过刷新，R1-P2-03） */
  async function loadBookmarksForOpen(capturedOpenGen: number): Promise<void> {
    if (!autoLoadOnOpen || bookmarks !== undefined || recents !== undefined) {
      return;
    }
    const hasIpcSource =
      listBookmarks !== undefined ||
      isTauriRuntime() ||
      getIpcTransportAdapter() !== null;
    if (!hasIpcSource && snapshot !== undefined && snapshot !== null) {
      return;
    }
    const mySeq = ++loadSeq;
    loadingList = true;
    try {
      const fresh = await (listBookmarks ?? bookmarksList)();
      if (
        disposed ||
        !open ||
        capturedOpenGen !== openGeneration ||
        mySeq !== loadSeq
      ) {
        return;
      }
      loadedSnapshot = fresh;
      preferLoadedSnapshot = true;
      onSnapshotChange?.(fresh);
    } catch (err) {
      if (
        disposed ||
        !open ||
        capturedOpenGen !== openGeneration ||
        mySeq !== loadSeq
      ) {
        return;
      }
      const normalized = sanitizeOpenQuicklyError(normalizeCommandError(err));
      errorMessage = `[${normalized.code}] ${normalized.message}`;
    } finally {
      if (
        !disposed &&
        capturedOpenGen === openGeneration &&
        mySeq === loadSeq
      ) {
        loadingList = false;
      }
    }
  }

  async function openCandidate(candidate: OpenQuicklyCandidate): Promise<void> {
    if (disposed || !open || submitting) {
      return;
    }
    const capturedOpenGen = openGeneration;
    const capturedSubmitGen = ++submitGeneration;
    submitting = true;
    errorMessage = null;

    let result: OpenQuicklyOpenResult;
    try {
      result = await executeOpenQuicklyCandidate(candidate, {
        focusOrOpenRepo: focusOrOpenRepo ?? windowFocusOrOpenRepo,
        preferredWindowLabel,
      });
    } catch (err) {
      if (
        disposed ||
        !open ||
        capturedOpenGen !== openGeneration ||
        capturedSubmitGen !== submitGeneration
      ) {
        return;
      }
      submitting = false;
      const normalized = sanitizeOpenQuicklyError(normalizeCommandError(err));
      errorMessage = `[${normalized.code}] ${normalized.message}`;
      return;
    }

    // 旧打开代次或旧提交代次的成功/失败响应严禁关闭或污染当前新面板（R1-P2-02）
    if (
      disposed ||
      !open ||
      capturedOpenGen !== openGeneration ||
      capturedSubmitGen !== submitGeneration
    ) {
      return;
    }

    submitting = false;

    if (!result.ok || result.response === null) {
      if (result.error) {
        errorMessage = `[${result.error.code}] ${result.error.message}`;
      }
      return;
    }

    const resp = result.response;
    // 仅确认已打开或聚焦既有窗口时记录独立模式运行期窗口映射，严格排除 ReservedConcurrent（R1-P2-03）
    if (result.openedNewWindow || result.focusedExistingWindow) {
      if (resp.repoId.trim().length > 0) {
        if (!runtimeOpenRepoIds.includes(resp.repoId)) {
          runtimeOpenRepoIds = [...runtimeOpenRepoIds, resp.repoId];
        }
        if (resp.windowLabel.trim().length > 0) {
          runtimeWindowsByRepoId = {
            ...runtimeWindowsByRepoId,
            [resp.repoId]: resp.windowLabel,
          };
        }
      }
      if (
        resp.canonicalWorktreePath.trim().length > 0 &&
        !runtimeOpenPaths.includes(resp.canonicalWorktreePath)
      ) {
        runtimeOpenPaths = [...runtimeOpenPaths, resp.canonicalWorktreePath];
      }
    }

    onOpenRepo?.(result);

    // 若回调期间面板已关闭或切换到新打开代次，绝不误关新面板
    if (
      disposed ||
      !open ||
      capturedOpenGen !== openGeneration ||
      capturedSubmitGen !== submitGeneration
    ) {
      return;
    }

    query = '';
    activeIndex = 0;
    closePanel(true);
  }

  function handleFormSubmit(event: SubmitEvent): void {
    event.preventDefault();
    const selected = candidates[clampedActiveIndex] ?? null;
    if (selected !== null) {
      void openCandidate(selected);
    }
  }

  function handleDialogKeyDown(event: KeyboardEvent): void {
    const action = resolveOpenQuicklyKeyAction(
      candidates,
      clampedActiveIndex,
      event,
    );
    switch (action.type) {
      case 'close':
        event.preventDefault();
        event.stopPropagation();
        closePanel(true);
        break;
      case 'move':
        event.preventDefault();
        activeIndex = action.nextIndex;
        break;
      case 'confirm':
        event.preventDefault();
        if (action.candidate !== null) {
          void openCandidate(action.candidate);
        }
        break;
      case 'none':
        break;
    }
  }

  // 监测 open 受控开关转换：打开时推进代次、捕获原焦点并刷新权威快照；关闭时推进代次并恢复原焦点
  $effect(() => {
    const isNowOpen = open;
    if (isNowOpen && !wasOpen) {
      wasOpen = true;
      untrack(() => {
        openGeneration += 1;
        submitGeneration += 1;
        const currentOpenGen = openGeneration;
        if (typeof document !== 'undefined' && previousFocusTarget === null) {
          previousFocusTarget = captureRestoreFocusTarget(document.activeElement);
        }
        query = initialQuery;
        activeIndex = 0;
        submitting = false;
        errorMessage = null;
        void loadBookmarksForOpen(currentOpenGen);
      });
    } else if (!isNowOpen && wasOpen) {
      wasOpen = false;
      untrack(() => {
        invalidateActiveSession();
        restorePreviousFocus();
      });
    }
  });

  // 输入框挂载且面板打开时立即聚焦搜索框
  $effect(() => {
    const el = inputEl;
    if (open && el !== null) {
      untrack(() => {
        el.focus();
      });
    }
  });

  // 面板打开期间兜底监听 Escape 关闭并恢复焦点（无需在非交互 dialog 容器上挂 onkeydown，零 a11y 告警）
  $effect(() => {
    if (!open || typeof window === 'undefined') {
      return undefined;
    }
    const handleOpenEscape = (event: KeyboardEvent): void => {
      if (event.defaultPrevented) {
        return;
      }
      if (event.key === 'Escape') {
        event.preventDefault();
        event.stopPropagation();
        closePanel(true);
      }
    };
    window.addEventListener('keydown', handleOpenEscape);
    return () => {
      window.removeEventListener('keydown', handleOpenEscape);
    };
  });

  // 独立挂载模式下监听全局快捷键 Cmd+Shift+O / Ctrl+Shift+O（以及 Windows Ctrl+O）
  $effect(() => {
    if (!listenGlobalShortcut || typeof window === 'undefined') {
      return undefined;
    }
    const currentPlatform = resolvedPlatform;
    const handleWindowKeyDown = (event: KeyboardEvent): void => {
      if (isOpenQuicklyShortcut(event, { platform: currentPlatform })) {
        event.preventDefault();
        if (open) {
          inputEl?.focus();
        } else {
          if (typeof document !== 'undefined') {
            previousFocusTarget = captureRestoreFocusTarget(document.activeElement);
          }
          onRequestOpen?.();
        }
      }
    };
    window.addEventListener('keydown', handleWindowKeyDown);
    return () => {
      window.removeEventListener('keydown', handleWindowKeyDown);
    };
  });
</script>

{#if open}
  <div class="open-quickly-panel-root" data-testid="open-quickly-panel">
  <div class="open-quickly-layer" data-testid="open-quickly-layer">
    <button
      type="button"
      class="open-quickly-backdrop"
      tabindex={-1}
      aria-label="关闭快速切换仓库面板"
      data-testid="open-quickly-backdrop"
      onclick={() => closePanel(true)}
    ></button>

    <div
      class="open-quickly-dialog"
      role="dialog"
      aria-modal="true"
      aria-labelledby={titleId}
      data-testid="open-quickly-dialog"
      data-focus-scope="global"
    >
      <header class="oq-header">
        <span id={titleId} class="oq-title">Open Quickly</span>
        <span class="oq-header-right">
          <kbd class="oq-shortcut">{shortcutBadgeText}</kbd>
          <button
            type="button"
            class="oq-close-btn"
            data-testid="open-quickly-close-btn"
            onclick={() => closePanel(true)}
          >
            Esc
          </button>
        </span>
      </header>

      <form class="oq-form" data-testid="open-quickly-form" onsubmit={handleFormSubmit}>
      <div class="oq-input-wrap">
        <svg
          class="oq-search-icon"
          width="14"
          height="14"
          viewBox="0 0 16 16"
          fill="none"
          stroke="currentColor"
          stroke-width="1.6"
          stroke-linecap="round"
          stroke-linejoin="round"
          aria-hidden="true"
        >
          <circle cx="7" cy="7" r="4.5" />
          <path d="M10.5 10.5L13.5 13.5" />
        </svg>
        <input
          id={inputId}
          type="text"
          class="oq-input"
          role="combobox"
          aria-label="快速搜索书签、最近仓库或输入本地路径"
          aria-autocomplete="list"
          aria-expanded="true"
          aria-controls={listboxId}
          aria-activedescendant={activeOptionId}
          data-testid="open-quickly-input"
          placeholder="搜索书签别名、路径、分支，或直接输入本地仓库路径…"
          value={query}
          disabled={submitting}
          {@attach (node) => {
            inputEl = node;
            return () => {
              inputEl = null;
            };
          }}
          onkeydown={handleDialogKeyDown}
          oninput={(event) => {
            query = event.currentTarget.value;
            activeIndex = 0;
            if (errorMessage !== null) {
              errorMessage = null;
            }
          }}
        />
      </div>
      </form>

      {#if errorMessage}
        <div
          class="oq-error"
          role="alert"
          data-testid="open-quickly-error"
        >
          {errorMessage}
        </div>
      {/if}

      <div
        id={listboxId}
        class="oq-listbox"
        role="listbox"
        aria-label="匹配仓库列表"
        data-testid="open-quickly-listbox"
      >
        {#if loadingList && candidates.length === 0}
          <p class="oq-empty" data-testid="open-quickly-loading">
            正在加载书签与最近仓库…
          </p>
        {:else if candidates.length === 0}
          <p class="oq-empty" data-testid="open-quickly-empty">
            暂无可选仓库；可直接输入本地 Git 仓库路径并按 Enter 打开。
          </p>
        {:else}
          {#each candidates as candidate, index (candidate.id)}
            {@const isSelected = index === clampedActiveIndex}
            <button
              type="button"
              id={`${idPrefix}-option-${index}`}
              class={['oq-option', isSelected && 'oq-option-active']}
              role="option"
              aria-selected={isSelected}
              data-testid={`open-quickly-option-${index}`}
              data-candidate-id={candidate.id}
              data-candidate-kind={candidate.kind}
              data-open={candidate.isOpen ? 'true' : 'false'}
              disabled={submitting}
              onmouseenter={() => {
                activeIndex = index;
              }}
              onkeydown={handleDialogKeyDown}
              onclick={() => void openCandidate(candidate)}
            >
              <span class="oq-option-main">
                <span class="oq-option-top">
                  <span class="oq-option-title">{candidate.title}</span>
                  <span class="oq-kind-tag">
                    {candidate.kind === 'bookmark'
                      ? '书签'
                      : candidate.kind === 'recent'
                        ? '最近'
                        : '直接打开路径'}
                  </span>
                  {#if candidate.folderName}
                    <span class="oq-folder-tag">{candidate.folderName}</span>
                  {/if}
                  {#if candidate.isOpen}
                    <span
                      class="oq-open-badge"
                      data-testid="open-quickly-focused-badge"
                      title={candidate.openWindowLabel
                        ? `已在窗口 ${candidate.openWindowLabel} 打开，选择后直接聚焦原窗`
                        : '已在窗口中打开，选择后直接聚焦原窗'}
                    >
                      已打开 · 聚焦窗口
                    </span>
                  {/if}
                </span>
                <span class="oq-option-path" title={candidate.worktreePath}>
                  {candidate.worktreePath}
                </span>
              </span>

              <span class="oq-option-meta">
                {#if candidate.branchLabel}
                  <span class="oq-branch-badge">{candidate.branchLabel}</span>
                {/if}
                {#if candidate.ahead > 0}
                  <span class="oq-delta-ahead">↑{candidate.ahead}</span>
                {/if}
                {#if candidate.behind > 0}
                  <span class="oq-delta-behind">↓{candidate.behind}</span>
                {/if}
                {#if candidate.dirty}
                  <span class="oq-dirty-badge">未提交</span>
                {/if}
              </span>
            </button>
          {/each}
        {/if}
      </div>

      <footer class="oq-footer">
        <span>↑/↓ 循环选择</span>
        <span>Enter 打开或聚焦原窗</span>
        <span>Esc 关闭并恢复焦点</span>
      </footer>
    </div>
  </div>
  </div>
{/if}

<style>
  .open-quickly-layer {
    position: fixed;
    inset: 0;
    z-index: 40;
    display: flex;
    align-items: flex-start;
    justify-content: center;
    padding-top: 10vh;
    padding-inline: var(--space-3);
    box-sizing: border-box;
  }

  .open-quickly-backdrop {
    position: fixed;
    inset: 0;
    border: none;
    padding: 0;
    margin: 0;
    background: rgba(0, 0, 0, 0.35);
    cursor: default;
  }

  .open-quickly-dialog {
    position: relative;
    z-index: 1;
    width: min(42rem, 100%);
    max-height: 70vh;
    display: flex;
    flex-direction: column;
    background: var(--bg-panel);
    color: var(--text-primary);
    border: var(--space-hairline) solid var(--border-strong);
    border-radius: var(--radius-md);
    font-family: var(--font-sans);
    font-size: var(--font-size-sm);
    line-height: var(--line-height-base);
    overflow: hidden;
  }

  .oq-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    padding: var(--space-2) var(--space-3);
    background: var(--bg-toolbar);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
  }

  .oq-title {
    font-size: var(--font-size-xs);
    font-weight: 600;
    letter-spacing: var(--letter-spacing-heading);
    color: var(--text-secondary);
  }

  .oq-header-right {
    display: inline-flex;
    align-items: center;
    gap: var(--space-2);
  }

  .oq-shortcut {
    padding: var(--space-hairline) var(--space-1);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    color: var(--text-muted);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
  }

  .oq-close-btn {
    padding: var(--space-hairline) var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    color: var(--text-secondary);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    cursor: pointer;
  }

  .oq-close-btn:hover {
    background: var(--bg-surface-hover);
    color: var(--text-primary);
  }

  .oq-input-wrap {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    padding: var(--space-2) var(--space-3);
    background: var(--bg-input);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
  }

  .oq-search-icon {
    flex-shrink: 0;
    color: var(--text-muted);
  }

  .oq-input {
    flex: 1;
    min-width: 0;
    border: none;
    padding: var(--space-1) 0;
    background: transparent;
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-md);
  }

  .oq-input:focus {
    outline: none;
  }

  .oq-error {
    padding: var(--space-2) var(--space-3);
    background: var(--status-error-bg);
    color: var(--status-error-text);
    font-size: var(--font-size-xs);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
  }

  .oq-listbox {
    display: flex;
    flex-direction: column;
    overflow-y: auto;
    padding: var(--space-1);
    gap: var(--space-half);
  }

  .oq-empty {
    margin: 0;
    padding: var(--space-3);
    text-align: center;
    font-size: var(--font-size-xs);
    color: var(--text-muted);
  }

  .oq-option {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    width: 100%;
    padding: var(--space-2);
    border: var(--space-hairline) solid transparent;
    border-radius: var(--radius-sm);
    background: transparent;
    color: var(--text-primary);
    text-align: left;
    cursor: pointer;
  }

  .oq-option:hover:not(:disabled) {
    background: var(--bg-surface-hover);
  }

  .oq-option-active {
    background: var(--bg-selected);
    border-color: var(--accent-primary);
  }

  .oq-option:disabled {
    opacity: 0.55;
    cursor: wait;
  }

  .oq-option-main {
    display: flex;
    flex-direction: column;
    gap: var(--space-half);
    flex: 1;
    min-width: 0;
  }

  .oq-option-top {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-1);
  }

  .oq-option-title {
    font-size: var(--font-size-sm);
    font-weight: 600;
    color: var(--text-primary);
  }

  .oq-kind-tag,
  .oq-folder-tag,
  .oq-branch-badge,
  .oq-open-badge,
  .oq-dirty-badge {
    display: inline-flex;
    align-items: center;
    padding: var(--space-hairline) var(--space-1);
    border-radius: var(--radius-pill);
    font-size: var(--font-size-xs);
    white-space: nowrap;
  }

  .oq-kind-tag {
    background: var(--bg-surface);
    color: var(--text-muted);
    border: var(--space-hairline) solid var(--border-subtle);
  }

  .oq-folder-tag {
    background: var(--bg-surface);
    color: var(--text-secondary);
  }

  .oq-open-badge {
    background: var(--status-success-bg);
    color: var(--status-success-text);
    font-weight: 600;
  }

  .oq-branch-badge {
    background: var(--bg-surface);
    border: var(--space-hairline) solid var(--border-subtle);
    color: var(--text-secondary);
    font-family: var(--font-mono);
  }

  .oq-dirty-badge {
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
  }

  .oq-option-path {
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    color: var(--text-muted);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .oq-option-meta {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1);
    flex-shrink: 0;
    font-size: var(--font-size-xs);
  }

  .oq-delta-ahead {
    font-family: var(--font-mono);
    color: var(--diff-add-text);
    font-weight: 600;
  }

  .oq-delta-behind {
    font-family: var(--font-mono);
    color: var(--diff-del-text);
    font-weight: 600;
  }

  .oq-footer {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    padding: var(--space-1) var(--space-3);
    background: var(--bg-toolbar);
    border-top: var(--space-hairline) solid var(--border-subtle);
    font-size: var(--font-size-xs);
    color: var(--text-muted);
  }
</style>
