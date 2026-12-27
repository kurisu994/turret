// 原生窗口文件/文件夹拖放打开仓库协调器：维护悬停遮罩态、按顺序安全打开或聚焦仓库，并对非 Git 路径脱敏提示。
import {
  normalizeCommandError,
  type CommandError,
  type NativeFileDropEvent,
  type WindowFocusResponse,
} from '$lib/ipc';
import { windowFocusOrOpenRepo } from '$lib/ipc_m11';
import { repoStore } from '$stores/repo.svelte';
import type { ShellNoticeInput } from './branch-operation-feedback';

/** 校验拖放路径不含 ASCII 控制字符 */
function containsControlChar(value: string): boolean {
  for (let i = 0; i < value.length; i += 1) {
    const code = value.charCodeAt(i);
    if (code <= 0x1f || code === 0x7f) {
      return true;
    }
  }
  return false;
}

/** 过滤并去重拖放事件传入的有效本地路径列表（保留路径首尾合法空格，仅用 trim 判空） */
export function sanitizeDroppedRepoPaths(paths: readonly string[]): string[] {
  const unique: string[] = [];
  const seen = new Set<string>();
  for (const raw of paths) {
    if (typeof raw !== 'string' || raw.trim().length === 0 || containsControlChar(raw)) {
      continue;
    }
    if (!seen.has(raw)) {
      seen.add(raw);
      unique.push(raw);
    }
  }
  return unique;
}

/** 原生文件拖放处理器的显式依赖 */
export interface NativeFileDropHandlerDeps {
  isMounted: () => boolean;
  isCloneInFlight: () => boolean;
  getWindowLabel: () => string;
  setHovering: (hovering: boolean) => void;
  nextOperationId: (prefix: string) => string;
  handleWindowFocusResult: (response: WindowFocusResponse) => void;
  setNotice: (notice: ShellNoticeInput) => void;
  sanitizeError: (error: CommandError) => CommandError;
  focusOrOpenRepo?: typeof windowFocusOrOpenRepo;
}

/** 创建原生窗口文件夹拖放事件处理器 */
export function createNativeFileDropHandler(deps: NativeFileDropHandlerDeps) {
  let dropSeq = 0;

  async function openDroppedPaths(paths: readonly string[]): Promise<void> {
    const validPaths = sanitizeDroppedRepoPaths(paths);
    if (validPaths.length === 0) {
      return;
    }
    const focusOrOpen = deps.focusOrOpenRepo ?? windowFocusOrOpenRepo;
    const mySeq = ++dropSeq;
    let currentWindowClaimed = repoStore.snapshot !== null;
    let firstError: CommandError | null = null;
    let openedCount = 0;

    for (const candidatePath of validPaths) {
      if (!deps.isMounted() || mySeq !== dropSeq) {
        return;
      }
      const preferredWindowLabel = currentWindowClaimed ? null : deps.getWindowLabel();
      try {
        const response = await focusOrOpen({
          path: candidatePath,
          preferredWindowLabel,
          requestId: deps.nextOperationId('drop-open'),
        });
        if (!deps.isMounted()) {
          return;
        }
        deps.handleWindowFocusResult(response);
        openedCount += 1;
        if (response.windowLabel.trim() === deps.getWindowLabel()) {
          currentWindowClaimed = true;
        }
      } catch (err) {
        if (!deps.isMounted()) {
          return;
        }
        if (firstError === null) {
          firstError = deps.sanitizeError(normalizeCommandError(err));
        }
      }
    }

    if (firstError !== null && deps.isMounted()) {
      deps.setNotice({
        level: openedCount > 0 ? 'warning' : 'error',
        category: openedCount > 0 ? 'partial' : 'error',
        title: openedCount > 0 ? '部分拖入路径无法打开' : '无法打开拖入的路径',
        message: `[${firstError.code}] ${firstError.message}`,
        nextStep: '请确认拖入的是有效的本地 Git 仓库目录后重试。',
        errorCode: firstError.code,
      });
    }
  }

  function handleDropEvent(event: NativeFileDropEvent): void {
    if (!deps.isMounted()) {
      return;
    }
    if (deps.isCloneInFlight()) {
      deps.setHovering(false);
      return;
    }
    if (event.type === 'enter') {
      deps.setHovering(sanitizeDroppedRepoPaths(event.paths).length > 0);
      return;
    }
    if (event.type === 'over') {
      deps.setHovering(true);
      return;
    }
    if (event.type === 'leave') {
      deps.setHovering(false);
      return;
    }
    if (event.type === 'drop') {
      deps.setHovering(false);
      void openDroppedPaths(event.paths);
    }
  }

  function reset(): void {
    dropSeq += 1;
    deps.setHovering(false);
  }

  return { handleDropEvent, reset };
}
