// 主壳键盘快捷键与焦点上下文控制：DOM 焦点解析、动作上下文构建、M1.1 壳级快捷键兜底与全局键盘路由。
import type { FocusScope } from '$lib/actions';
import type { FileStatusEntry, PullStrategy } from '$lib/ipc';
import { actionsStore } from '$stores/actions.svelte';
import { draftStore, resolveDomFocusContext } from '$stores/draft.svelte';
import type { FocusStore, KeyboardEventLike, KeyboardPlatform } from '$stores/focus.svelte';
import { repoStore } from '$stores/repo.svelte';
import type { ShellActiveView } from './shell-constants';

/** 非文本可输入型 `<input type="...">` 集合（不拥有文本撤销栈，不应阻断仓库级快捷键） */
const NON_TEXT_INPUT_TYPES: ReadonlySet<string> = new Set([
  'button',
  'checkbox',
  'color',
  'file',
  'hidden',
  'image',
  'radio',
  'range',
  'reset',
  'submit',
]);

/** 工具栏键盘路由所需的最小控制器接口 */
export interface ShellToolbarKeyboardController {
  handleKeyDown(
    event: KeyboardEvent,
    options: {
      platform: KeyboardPlatform;
      contextOverride: ReturnType<typeof buildRuntimeActionContext>;
    },
  ): Promise<unknown>;
}

const VALID_FOCUS_SCOPES: ReadonlySet<FocusScope> = new Set<FocusScope>([
  'global',
  'bookmarks',
  'sidebar',
  'working_copy',
  'file_list',
  'composer',
  'commit_list',
  'stash_list',
  'diff_viewer',
  'text_input',
]);

/** 键盘/焦点控制器显式依赖 */
export interface KeyboardFocusControllerDeps {
  focusStore: FocusStore;
  isModalOpen: () => boolean;
  getKeyboardPlatform: () => KeyboardPlatform;
  getActiveView: () => ShellActiveView;
  getActiveToolbarController: () => ShellToolbarKeyboardController | null;
  getSelectedFileEntry: () => FileStatusEntry | null;
  getAllowMessageOnlyAmendNow: () => boolean;
  getHasUpstream: () => boolean;
  getIsAnyOperationBusy: () => boolean;
  /** 当前活跃仓库是否处于前端或后端恢复锁（恢复期间阻断工作区写快捷键但保留 Refresh，R2-P1-07） */
  getIsRepoNeedsRecovery?: () => boolean;
  /** 统一工作区写能力阻断态查询（R2-P1-07） */
  getIsWorkingCopyWriteBlocked?: () => boolean;
  getCanFetchNow: () => boolean;
  getCanPullNow: () => boolean;
  getCanPushNow: () => boolean;
  getCanNewBranchNow: () => boolean;
  getCanCheckoutBranchNow: () => boolean;
  getCanCommitNow: () => boolean;
  getCanAiGenerateNow: () => boolean;
  getActivePullStrategy: () => PullStrategy;
  runSyncFetch: () => Promise<unknown>;
  runSyncPull: (options?: { strategy?: PullStrategy }) => Promise<unknown>;
  runSyncPush: () => Promise<unknown>;
  openCloneDialogFromAction: () => void;
  switchToWorkingCopyView: () => void;
  switchToBookmarksView: () => void;
  switchToHistoryView: () => void;
  switchToStashesView?: () => void;
  openStashSaveDialog?: () => void;
  openNewBranchDialog: (startPoint?: string | null) => void;
  openCheckoutBranchDialog: () => void;
  openNewTagDialog?: () => void;
  getCanUndoNow?: () => boolean;
  openUndoPreview?: () => void | Promise<void>;
  handleToggleAmendAction: () => Promise<void>;
  handleCommitAction: () => Promise<void>;
}

function readNodeAttribute(node: object, attrName: string): string | null {
  const getAttribute = Reflect.get(node, 'getAttribute');
  if (typeof getAttribute !== 'function') {
    return null;
  }
  const value: unknown = (getAttribute as (name: string) => unknown).call(
    node,
    attrName,
  );
  return typeof value === 'string' ? value : null;
}

function resolveParentNode(node: object): object | null {
  const parentEl = Reflect.get(node, 'parentElement');
  if (parentEl !== null && typeof parentEl === 'object') {
    return parentEl;
  }
  const parentNode = Reflect.get(node, 'parentNode');
  if (parentNode !== null && typeof parentNode === 'object') {
    return parentNode;
  }
  const customParent = Reflect.get(node, 'parent');
  if (customParent !== null && typeof customParent === 'object') {
    return customParent;
  }
  return null;
}

function isEditableContentEditableValue(rawValue: string): boolean {
  const normalized = rawValue.trim().toLowerCase();
  return (
    normalized === '' ||
    normalized === 'true' ||
    normalized === 'plaintext-only'
  );
}

/**
 * 判定单个 DOM 节点（或其祖先链路）是否处于可编辑文本输入区域（20C.3 严格文本焦点优先）：
 * - `<textarea>`（非只读且未禁用）；
 * - 标准可输入 `<input>`（排除 button/checkbox/radio/file/range/color/submit/reset/image/hidden 等非文本输入类型，且非只读未禁用）；
 * - `[contenteditable]`（`isContentEditable === true` 或自身/祖先声明 `contenteditable=""` / `"true"` / `"plaintext-only"`，遇到显式 `"false"` 终止继承）。
 */
export function isEditableTextTarget(node: unknown): boolean {
  if (node === null || node === undefined || typeof node !== 'object') {
    return false;
  }

  const tag = String(
    Reflect.get(node, 'tagName') ?? Reflect.get(node, 'tag') ?? '',
  ).toUpperCase();

  if (tag === 'TEXTAREA') {
    const readOnly =
      Reflect.get(node, 'readOnly') === true ||
      readNodeAttribute(node, 'readonly') !== null;
    const disabled =
      Reflect.get(node, 'disabled') === true ||
      readNodeAttribute(node, 'disabled') !== null;
    return !readOnly && !disabled;
  }

  if (tag === 'INPUT') {
    const rawType =
      (typeof Reflect.get(node, 'type') === 'string'
        ? (Reflect.get(node, 'type') as string)
        : readNodeAttribute(node, 'type')) ?? 'text';
    const normalizedType = rawType.trim().toLowerCase() || 'text';
    if (NON_TEXT_INPUT_TYPES.has(normalizedType)) {
      return false;
    }
    const readOnly =
      Reflect.get(node, 'readOnly') === true ||
      readNodeAttribute(node, 'readonly') !== null;
    const disabled =
      Reflect.get(node, 'disabled') === true ||
      readNodeAttribute(node, 'disabled') !== null;
    return !readOnly && !disabled;
  }

  if (Reflect.get(node, 'isContentEditable') === true) {
    return true;
  }

  let cursor: object | null = node;
  let guard = 0;
  while (cursor !== null && guard < 64) {
    const rawAttr = readNodeAttribute(cursor, 'contenteditable');
    if (rawAttr !== null) {
      if (rawAttr.trim().toLowerCase() === 'false') {
        return false;
      }
      if (isEditableContentEditableValue(rawAttr)) {
        return true;
      }
    }
    const propCe = Reflect.get(cursor, 'contentEditable');
    if (typeof propCe === 'string') {
      const normalizedProp = propCe.trim().toLowerCase();
      if (normalizedProp === 'false') {
        return false;
      }
      if (
        normalizedProp !== 'inherit' &&
        isEditableContentEditableValue(normalizedProp)
      ) {
        return true;
      }
    }
    if (Reflect.get(cursor, 'isContentEditable') === true) {
      return true;
    }
    cursor = resolveParentNode(cursor);
    guard += 1;
  }

  return false;
}

/** 联合判定键盘事件的 `event.target` 与当前 `document.activeElement` 是否任一位于可编辑文本输入区 */
export function isKeyboardEventInEditableText(
  event: { readonly target?: unknown } | null | undefined,
  activeElement?: unknown,
): boolean {
  const active =
    activeElement !== undefined
      ? activeElement
      : typeof document !== 'undefined'
        ? document.activeElement
        : null;
  return isEditableTextTarget(event?.target ?? null) || isEditableTextTarget(active);
}

/**
 * 解析快捷键的逻辑字符（W1B-R1-P2-02）：
 * - 优先使用有效的 `event.key`（如 Windows QWERTZ 布局下按下物理 Y 键产出 `key='z', code='KeyY'` 时，必须识别为 `'z'` 而非 `'y'`）；
 * - 仅在 `event.key` 不可用（缺失、空白、控制字符、`Unidentified`/`Dead`/`Process` 或非 ASCII 输入法字符）时才回退至物理键位 `event.code`。
 */
function resolveShortcutLogicalLetter(event: KeyboardEventLike): string | null {
  const rawKey = typeof event.key === 'string' ? event.key : '';
  const normalizedKey = rawKey.trim().toLowerCase();
  if (
    normalizedKey.length === 1 &&
    normalizedKey >= '!' &&
    normalizedKey <= '~' &&
    event.altKey !== true
  ) {
    return normalizedKey;
  }
  const rawCode = typeof event.code === 'string' ? event.code : '';
  const codeMatch = /^Key([A-Z])$/.exec(rawCode);
  return codeMatch ? codeMatch[1].toLowerCase() : null;
}

/** 判定键盘事件是否精确匹配仓库撤销快捷键（macOS Cmd+Z / Windows Ctrl+Z，不含 Shift/Alt；优先依据有效 event.key 兼容 QWERTZ 等布局） */
export function isRepoUndoShortcutEvent(
  event: KeyboardEventLike,
  platform: KeyboardPlatform,
): boolean {
  const primaryMod =
    platform === 'macos'
      ? event.metaKey === true && event.ctrlKey !== true
      : event.ctrlKey === true && event.metaKey !== true;
  if (!primaryMod || event.altKey === true || event.shiftKey === true) {
    return false;
  }
  return resolveShortcutLogicalLetter(event) === 'z';
}

/**
 * 判定键盘事件是否属于原生文本重做快捷键（macOS Cmd+Shift+Z / Windows Ctrl+Y 或 Ctrl+Shift+Z）：
 * - 优先依据有效的 `event.key` 判断，仅在 `event.key` 不可用时回退至 `event.code`（避免 QWERTZ 布局 `key='z', code='KeyY'` 被误判为 Ctrl+Y）；
 * - 无论焦点是否位于文本输入框，一律绝不拦截、绝不调用 preventDefault，亦不触发仓库级操作。
 */
export function isNativeRedoShortcutEvent(
  event: KeyboardEventLike,
  platform: KeyboardPlatform,
): boolean {
  if (event.altKey === true) {
    return false;
  }
  const letter = resolveShortcutLogicalLetter(event);
  if (platform === 'macos') {
    return (
      event.metaKey === true &&
      event.ctrlKey !== true &&
      event.shiftKey === true &&
      letter === 'z'
    );
  }
  const isCtrlY =
    event.ctrlKey === true &&
    event.metaKey !== true &&
    event.shiftKey !== true &&
    letter === 'y';
  const isCtrlShiftZ =
    event.ctrlKey === true &&
    event.metaKey !== true &&
    event.shiftKey === true &&
    letter === 'z';
  return isCtrlY || isCtrlShiftZ;
}

function resolveFocusScopeFromElement(element: Element | null): FocusScope {
  const scopeHost = element?.closest('[data-focus-scope]');
  const rawScope = scopeHost?.getAttribute('data-focus-scope') ?? null;
  if (rawScope && VALID_FOCUS_SCOPES.has(rawScope as FocusScope)) {
    return rawScope as FocusScope;
  }
  return 'working_copy';
}

function buildRuntimeActionContext(
  scope: FocusScope,
  isTextInput: boolean,
  deps: Pick<
    KeyboardFocusControllerDeps,
    | 'isModalOpen'
    | 'getSelectedFileEntry'
    | 'getHasUpstream'
    | 'getIsAnyOperationBusy'
    | 'getIsRepoNeedsRecovery'
    | 'getIsWorkingCopyWriteBlocked'
    | 'getAllowMessageOnlyAmendNow'
  >,
) {
  const snap = repoStore.snapshot;
  // R2-P1-07：模态打开或仓库处于前端/后端恢复锁时，收口工作区写能力前提但不置 isBusy，从而保留 repo.refresh 可用
  const writeBlocked =
    deps.isModalOpen() ||
    deps.getIsRepoNeedsRecovery?.() === true ||
    deps.getIsWorkingCopyWriteBlocked?.() === true;
  return {
    focusScope: scope,
    isTextInputFocused: isTextInput,
    hasRepo: repoStore.hasRepo,
    hasSelection: !writeBlocked && deps.getSelectedFileEntry() !== null,
    hasStagedChanges: !writeBlocked && repoStore.hasStagedChanges,
    hasUnstagedChanges:
      !writeBlocked && snap !== null && snap.allowedActions.canStage,
    hasActiveOperation: !writeBlocked && repoStore.hasActiveOperation,
    hasUpstream: deps.getHasUpstream(),
    isBusy: deps.getIsAnyOperationBusy(),
    allowMessageOnlyAmend: !writeBlocked && deps.getAllowMessageOnlyAmendNow(),
  };
}

/** 创建主壳键盘与焦点上下文控制器 */
export function createKeyboardFocusController(deps: KeyboardFocusControllerDeps) {
  function syncFocusFromDom(
    eventTarget?: EventTarget | Element | null,
  ): { scope: FocusScope; isTextInput: boolean } {
    const active = typeof document !== 'undefined' ? document.activeElement : null;
    const domCtx = resolveDomFocusContext(eventTarget ?? active, 'working_copy');
    const isTextInput =
      domCtx.isTextInputFocused ||
      isEditableTextTarget(active) ||
      isEditableTextTarget(eventTarget ?? null);
    const scope = VALID_FOCUS_SCOPES.has(domCtx.focusScope)
      ? domCtx.focusScope
      : resolveFocusScopeFromElement(active);
    actionsStore.setFocusState(scope, isTextInput);
    deps.focusStore.setScope(scope, { isTextInputFocused: isTextInput });
    return { scope, isTextInput };
  }

  function buildActionContext(scope: FocusScope, isTextInput: boolean) {
    return buildRuntimeActionContext(scope, isTextInput, deps);
  }

  /**
   * 处理 M1.1 壳级快捷键兜底（仅当 ToolbarController 尚未挂载时启用，防止与原生菜单重复执行）：
   * 文本输入聚焦时，所有 `disabled_in_text_input` 动作（Fetch / Pull / Push / New Branch / Checkout / History）绝不误触。
   */
  function handleM11ShellShortcutFallback(
    event: KeyboardEvent,
    scope: FocusScope,
    isTextInput: boolean,
  ): boolean {
    if (event.defaultPrevented || event.repeat) {
      return false;
    }
    const keyboardPlatform = deps.getKeyboardPlatform();
    const primaryMod =
      keyboardPlatform === 'macos'
        ? event.metaKey && !event.ctrlKey
        : event.ctrlKey && !event.metaKey;
    if (!primaryMod) {
      return false;
    }

    const lowerKey = event.key.toLowerCase();

    // Cmd/Ctrl+Alt+F：执行远端 Fetch（disabled_in_text_input，默认 prune: false）
    if (
      event.altKey &&
      !event.shiftKey &&
      (event.code === 'KeyF' || lowerKey === 'f')
    ) {
      if (isTextInput || !deps.getCanFetchNow()) {
        return false;
      }
      event.preventDefault();
      void deps.runSyncFetch().catch(() => {});
      return true;
    }

    if (event.altKey) {
      return false;
    }

    // 原生重做（macOS Cmd+Shift+Z / Windows Ctrl+Y / Ctrl+Shift+Z）：绝不拦截或触发仓库级重做
    if (isNativeRedoShortcutEvent(event, keyboardPlatform)) {
      return false;
    }

    // Cmd/Ctrl+Z（20C.3 仓库级撤销）：严格文本焦点优先，输入态绝不拦截；非输入态且允许撤销时打开撤销预览
    if (isRepoUndoShortcutEvent(event, keyboardPlatform)) {
      const undoBlocked =
        deps.isModalOpen() ||
        deps.getIsRepoNeedsRecovery?.() === true ||
        deps.getIsWorkingCopyWriteBlocked?.() === true ||
        deps.getIsAnyOperationBusy();
      if (
        isTextInput ||
        undoBlocked ||
        !repoStore.hasRepo ||
        deps.getCanUndoNow?.() !== true ||
        !deps.openUndoPreview
      ) {
        return false;
      }
      event.preventDefault();
      void Promise.resolve(deps.openUndoPreview()).catch(() => {});
      return true;
    }

    // Cmd/Ctrl+Shift+N：打开 Clone Repository 对话框（app_handles，未打开仓库与文本输入态亦可直达；模态打开期间互斥禁止，W1B-R1-P0-01）
    if (event.shiftKey && (lowerKey === 'n' || event.code === 'KeyN')) {
      if (deps.isModalOpen()) {
        return false;
      }
      event.preventDefault();
      deps.openCloneDialogFromAction();
      return true;
    }

    // Cmd/Ctrl+0：切换书签管理视图（app_handles，输入态亦可直达）
    if (!event.shiftKey && (lowerKey === '0' || event.code === 'Digit0')) {
      event.preventDefault();
      if (deps.getActiveView() === 'bookmarks' && repoStore.hasRepo) {
        deps.switchToWorkingCopyView();
      } else {
        deps.switchToBookmarksView();
      }
      return true;
    }

    // Cmd/Ctrl+2：切换提交历史视图（disabled_in_text_input，需已打开仓库）
    if (!event.shiftKey && (lowerKey === '2' || event.code === 'Digit2')) {
      if (isTextInput || !repoStore.hasRepo) {
        return false;
      }
      event.preventDefault();
      deps.switchToHistoryView();
      return true;
    }

    // Cmd/Ctrl+3：切换 Stashes 视图（disabled_in_text_input，需已打开仓库）
    if (!event.shiftKey && (lowerKey === '3' || event.code === 'Digit3')) {
      if (isTextInput || !repoStore.hasRepo || !deps.switchToStashesView) {
        return false;
      }
      event.preventDefault();
      deps.switchToStashesView();
      return true;
    }

    // Cmd/Ctrl+Shift+S：打开保存 Stash 对话框（disabled_in_text_input，恢复锁与模态期间禁用）
    if (event.shiftKey && (lowerKey === 's' || event.code === 'KeyS')) {
      const blocked =
        deps.isModalOpen() ||
        deps.getIsRepoNeedsRecovery?.() === true ||
        deps.getIsWorkingCopyWriteBlocked?.() === true ||
        deps.getIsAnyOperationBusy();
      if (isTextInput || !repoStore.hasRepo || blocked || !deps.openStashSaveDialog) {
        return false;
      }
      event.preventDefault();
      deps.openStashSaveDialog();
      return true;
    }

    // Cmd/Ctrl+B：打开新建分支对话框（disabled_in_text_input）
    if (!event.shiftKey && (lowerKey === 'b' || event.code === 'KeyB')) {
      if (isTextInput || !deps.getCanNewBranchNow()) {
        return false;
      }
      event.preventDefault();
      deps.openNewBranchDialog(null);
      return true;
    }

    // Cmd/Ctrl+Shift+B：打开检出引用对话框（disabled_in_text_input）
    if (event.shiftKey && (lowerKey === 'b' || event.code === 'KeyB')) {
      if (isTextInput || !deps.getCanCheckoutBranchNow()) {
        return false;
      }
      event.preventDefault();
      deps.openCheckoutBranchDialog();
      return true;
    }

    // Cmd/Ctrl+T：打开新建标签对话框（12E.2，disabled_in_text_input，Unborn/恢复锁/模态期间禁用）
    if (!event.shiftKey && (lowerKey === 't' || event.code === 'KeyT')) {
      const tagBlocked =
        deps.isModalOpen() ||
        deps.getIsRepoNeedsRecovery?.() === true ||
        deps.getIsWorkingCopyWriteBlocked?.() === true ||
        deps.getIsAnyOperationBusy();
      if (
        isTextInput ||
        !repoStore.hasRepo ||
        repoStore.snapshot?.headKind === 'Unborn' ||
        tagBlocked ||
        !deps.openNewTagDialog
      ) {
        return false;
      }
      event.preventDefault();
      deps.openNewTagDialog();
      return true;
    }

    // Cmd/Ctrl+Shift+L：执行远端 Pull（disabled_in_text_input，遵循当前仓策略）
    if (event.shiftKey && (lowerKey === 'l' || event.code === 'KeyL')) {
      if (isTextInput || !deps.getCanPullNow()) {
        return false;
      }
      event.preventDefault();
      void deps
        .runSyncPull({ strategy: deps.getActivePullStrategy() })
        .catch(() => {});
      return true;
    }

    // Cmd/Ctrl+Shift+P：执行远端 Push（disabled_in_text_input，绝不自动升级为 Publish）
    if (event.shiftKey && (lowerKey === 'p' || event.code === 'KeyP')) {
      if (isTextInput || !deps.getCanPushNow()) {
        return false;
      }
      event.preventDefault();
      void deps.runSyncPush().catch(() => {});
      return true;
    }

    const activeView = deps.getActiveView();
    const writeBlocked =
      deps.isModalOpen() ||
      deps.getIsRepoNeedsRecovery?.() === true ||
      deps.getIsWorkingCopyWriteBlocked?.() === true;
    const inCommitScope =
      activeView === 'working_copy' &&
      (scope === 'working_copy' || scope === 'composer');

    // Cmd/Ctrl+Shift+M：切换 Amend Last Commit（working_copy / composer 作用域；恢复锁与模态期间禁用，R2-P1-07）
    if (event.shiftKey && (lowerKey === 'm' || event.code === 'KeyM')) {
      if (
        !inCommitScope ||
        !repoStore.hasRepo ||
        deps.getIsAnyOperationBusy() ||
        writeBlocked
      ) {
        return false;
      }
      event.preventDefault();
      void deps.handleToggleAmendAction();
      return true;
    }

    // 仅改说明 Amend（无新增暂存变更）下放行 Cmd/Ctrl+Enter 提交与 Cmd/Ctrl+Shift+G AI 生成（严格校验基准就绪与未处于恢复/模态阻断）
    const canMessageOnlyAmend =
      !writeBlocked &&
      inCommitScope &&
      repoStore.hasRepo &&
      !repoStore.hasStagedChanges &&
      deps.getAllowMessageOnlyAmendNow();

    if (canMessageOnlyAmend && !event.shiftKey && event.key === 'Enter') {
      if (
        deps.getIsAnyOperationBusy() ||
        draftStore.amendBaselineLoading ||
        !deps.getCanCommitNow()
      ) {
        return false;
      }
      event.preventDefault();
      void deps.handleCommitAction();
      return true;
    }

    if (
      canMessageOnlyAmend &&
      event.shiftKey &&
      (lowerKey === 'g' || event.code === 'KeyG')
    ) {
      if (draftStore.amendBaselineLoading || !deps.getCanAiGenerateNow()) {
        return false;
      }
      const aiHandler = actionsStore.getHandler('composer.ai_generate');
      if (!aiHandler) {
        return false;
      }
      event.preventDefault();
      void Promise.resolve(
        aiHandler(buildActionContext(scope, isTextInput)),
      ).catch(() => {});
      return true;
    }

    return false;
  }

  function handleGlobalKeyDown(event: KeyboardEvent): void {
    if (event.defaultPrevented || event.isComposing) {
      return;
    }
    // 模态面板、撤销预览、Clone 对话框或分支操作对话框打开期间由其内部接管输入、Enter 确认与 Escape 关闭
    if (deps.isModalOpen()) {
      return;
    }
    const platform = deps.getKeyboardPlatform();
    // 原生重做快捷键绝不触发仓库级撤销/重做，原样放行给浏览器/WebView
    if (isNativeRedoShortcutEvent(event, platform)) {
      return;
    }
    const { scope, isTextInput } = syncFocusFromDom(event.target);
    // 文本焦点优先：输入框/textarea/contenteditable 内按下 Cmd+Z / Ctrl+Z 严禁 preventDefault 或触发仓库级撤销
    if (isTextInput && isRepoUndoShortcutEvent(event, platform)) {
      return;
    }
    const ctx = buildActionContext(scope, isTextInput);
    void actionsStore.handleKeyDown(event, ctx);
    if (event.defaultPrevented) {
      return;
    }
    // 统一经 ToolbarController 路由 11B/11C/20C.3 快捷键（含 edit.undo / branch.* / remote.* 等），
    // 与原生菜单和工具栏按钮共用同一防双触发窗口、in-flight 互斥锁与文本输入保护策略。
    const toolbarController = deps.getActiveToolbarController();
    if (toolbarController !== null) {
      void toolbarController.handleKeyDown(event, {
        platform,
        contextOverride: ctx,
      });
      return;
    }
    handleM11ShellShortcutFallback(event, scope, isTextInput);
  }

  /** 绑定窗口级 keydown / focusin / focusout 监听并返回解绑函数 */
  function attachDomListeners(): () => void {
    if (typeof window === 'undefined' || typeof window.addEventListener !== 'function') {
      return () => {};
    }
    const onKeyDown = (event: KeyboardEvent) => {
      void handleGlobalKeyDown(event);
    };
    const onFocusChange = () => {
      syncFocusFromDom();
    };
    window.addEventListener('keydown', onKeyDown);
    window.addEventListener('focusin', onFocusChange);
    window.addEventListener('focusout', onFocusChange);
    return () => {
      window.removeEventListener('keydown', onKeyDown);
      window.removeEventListener('focusin', onFocusChange);
      window.removeEventListener('focusout', onFocusChange);
    };
  }

  return {
    syncFocusFromDom,
    attachDomListeners,
    buildActionContext,
    handleM11ShellShortcutFallback,
    handleGlobalKeyDown,
  };
}
