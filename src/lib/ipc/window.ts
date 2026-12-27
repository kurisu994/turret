// 窗口聚焦、原生窗口几何计算与窗口绑定仓库快照协议

import type { CommandError } from './errors';
import type { RepoSnapshot } from './models';
import type { UnlistenFn } from './protocol';
import { hasOperationIdControlChar } from './validation';

/** 窗口聚焦或开窗结果枚举常量 */
export const WINDOW_FOCUS_OUTCOMES = [
  'OpenedNew',
  'FocusedExisting',
  'ReservedConcurrent',
] as const;

/** 窗口聚焦或开窗结果类型 */
export type WindowFocusOutcome = (typeof WINDOW_FOCUS_OUTCOMES)[number];

/** 聚焦已有仓库窗口或打开新窗口的请求 */
export interface WindowFocusRequest {
  path: string;
  preferredWindowLabel: string | null;
  requestId: string;
}

/** 聚焦已有仓库窗口或打开新窗口的响应 */
export interface WindowFocusResponse {
  outcome: WindowFocusOutcome;
  windowLabel: string;
  repoId: string;
  canonicalWorktreePath: string;
  canonicalGitDirPath: string;
  snapshot: RepoSnapshot | null;
}
const WINDOW_FOCUS_OUTCOME_SET: ReadonlySet<string> = new Set(
  WINDOW_FOCUS_OUTCOMES,
);

/** 判定给定值是否为合法的 WindowFocusOutcome */
export function isWindowFocusOutcome(
  value: unknown,
): value is WindowFocusOutcome {
  return typeof value === 'string' && WINDOW_FOCUS_OUTCOME_SET.has(value);
}

/** 原生显示器逻辑工作区描述（与 layout.svelte.ts 的 DisplayRect 严格对齐） */
export interface NativeMonitorInfo {
  displayId: string;
  x: number;
  y: number;
  width: number;
  height: number;
  scaleFactor: number;
  isPrimary: boolean;
}

/** 原生桌面窗口实时逻辑几何快照 */
export interface NativeWindowGeometry {
  displayId: string | null;
  x: number;
  y: number;
  width: number;
  height: number;
  scaleFactor: number;
}

/** 原生窗口关闭请求事件抽象 */
export interface NativeWindowCloseEvent {
  preventDefault(): void;
}

/** 原生桌面窗口文件拖放事件抽象（统一收口 Tauri onDragDropEvent 与测试注入） */
export type NativeFileDropEvent =
  | { type: 'enter'; paths: readonly string[] }
  | { type: 'over' }
  | { type: 'drop'; paths: readonly string[] }
  | { type: 'leave' };

/** 原生桌面窗口几何与生命周期桥接接口（集中封装 Tauri 窗口与 DPI 能力，非 Tauri 环境降级为 null） */
export interface NativeWindowBridge {
  readGeometry(): Promise<NativeWindowGeometry | null>;
  listMonitors(): Promise<NativeMonitorInfo[]>;
  applyGeometry(bounds: {
    x: number;
    y: number;
    width: number;
    height: number;
  }): Promise<void>;
  minimize(): Promise<void>;
  close(): Promise<void>;
  destroy(): Promise<void>;
  onResized(
    handler: (size: { width: number; height: number; scaleFactor: number }) => void,
  ): Promise<UnlistenFn>;
  onMoved(
    handler: (pos: { x: number; y: number; scaleFactor: number }) => void,
  ): Promise<UnlistenFn>;
  onScaleChanged(
    handler: (payload: { scaleFactor: number; width: number; height: number }) => void,
  ): Promise<UnlistenFn>;
  onCloseRequested(
    handler: (event: NativeWindowCloseEvent) => void | Promise<void>,
  ): Promise<UnlistenFn>;
  /** 可选：订阅系统文件/文件夹拖放事件（非拖放测试桩可省略） */
  onDragDrop?: (
    handler: (event: NativeFileDropEvent) => void,
  ) => Promise<UnlistenFn>;
}

interface PhysicalPointLike {
  x: number;
  y: number;
  toLogical?: (scaleFactor: number) => { x: number; y: number };
}

interface PhysicalSizeLike {
  width: number;
  height: number;
  toLogical?: (scaleFactor: number) => { width: number; height: number };
}

interface TauriMonitorLike {
  name: string | null;
  position: PhysicalPointLike;
  size: PhysicalSizeLike;
  workArea?: {
    position: PhysicalPointLike;
    size: PhysicalSizeLike;
  };
  scaleFactor: number;
}

/** 规整缩放因子，非法值回退为 1 */
export function safeScaleFactor(value: number): number {
  return typeof value === 'number' && Number.isFinite(value) && value > 0 ? value : 1;
}

/** 将物理点换算为逻辑坐标并取整 */
export function toLogicalPoint(
  point: PhysicalPointLike,
  scaleFactor: number,
): { x: number; y: number } {
  const scale = safeScaleFactor(scaleFactor);
  if (typeof point.toLogical === 'function') {
    const converted = point.toLogical(scale);
    return { x: Math.round(converted.x), y: Math.round(converted.y) };
  }
  return { x: Math.round(point.x / scale), y: Math.round(point.y / scale) };
}

/** 将物理尺寸换算为逻辑尺寸并取整 */
export function toLogicalSize(
  size: PhysicalSizeLike,
  scaleFactor: number,
): { width: number; height: number } {
  const scale = safeScaleFactor(scaleFactor);
  if (typeof size.toLogical === 'function') {
    const converted = size.toLogical(scale);
    return { width: Math.round(converted.width), height: Math.round(converted.height) };
  }
  return { width: Math.round(size.width / scale), height: Math.round(size.height / scale) };
}

/** 从显示器名称或几何信息派生稳定显示标识 */
export function deriveMonitorDisplayId(monitor: TauriMonitorLike): string {
  const trimmedName = monitor.name?.trim() ?? '';
  if (trimmedName.length > 0) {
    return trimmedName;
  }
  return `monitor:${monitor.position.x},${monitor.position.y},${monitor.size.width}x${monitor.size.height}`;
}

function isSameMonitor(
  candidate: TauriMonitorLike,
  reference: TauriMonitorLike | null,
): boolean {
  if (reference === null) {
    return false;
  }
  return (
    candidate.name === reference.name &&
    candidate.position.x === reference.position.x &&
    candidate.position.y === reference.position.y &&
    candidate.size.width === reference.size.width &&
    candidate.size.height === reference.size.height
  );
}

/** 将 Tauri 显示器信息转换为前端逻辑工作区描述 */
export function toNativeMonitorInfo(
  monitor: TauriMonitorLike,
  primary: TauriMonitorLike | null,
): NativeMonitorInfo {
  const scale = safeScaleFactor(monitor.scaleFactor);
  const areaPos = monitor.workArea?.position ?? monitor.position;
  const areaSize = monitor.workArea?.size ?? monitor.size;
  const logicalPos = toLogicalPoint(areaPos, scale);
  const logicalSize = toLogicalSize(areaSize, scale);

  return {
    displayId: deriveMonitorDisplayId(monitor),
    x: logicalPos.x,
    y: logicalPos.y,
    width: Math.max(1, logicalSize.width),
    height: Math.max(1, logicalSize.height),
    scaleFactor: scale,
    isPrimary: isSameMonitor(monitor, primary),
  };
}

/** 查询当前窗口已绑定仓库初始快照的冻结 action_dispatch 动作前缀（11A P1-04） */
export const WINDOW_BOUND_REPO_SNAPSHOT_ACTION_PREFIX = 'window.bound_repo_snapshot';

/** 新窗口启动查询调用方窗口已绑定仓库的初始快照响应（与后端 action_dispatch 契约 100% 对齐） */
export interface WindowBoundRepoSnapshot {
  windowLabel: string;
  repoId: string;
  snapshot: RepoSnapshot;
}

/** 构造查询调用方窗口绑定仓库初始快照的 action_dispatch actionId（无后缀或带当前窗口标签后缀） */
export function buildWindowBoundRepoSnapshotActionId(
  windowLabel?: string | null,
): string {
  if (windowLabel === undefined || windowLabel === null) {
    return WINDOW_BOUND_REPO_SNAPSHOT_ACTION_PREFIX;
  }
  const trimmed = windowLabel.trim();
  if (trimmed.length === 0) {
    return WINDOW_BOUND_REPO_SNAPSHOT_ACTION_PREFIX;
  }
  if (hasOperationIdControlChar(trimmed)) {
    const err: CommandError = {
      code: 'InvalidInput',
      message: 'windowLabel 不得包含控制字符。',
      retryable: false,
      details: { reason: 'invalid_window_label' },
    };
    throw err;
  }
  return `${WINDOW_BOUND_REPO_SNAPSHOT_ACTION_PREFIX}:${trimmed}`;
}

/** 运行时校验对象是否符合 RepoSnapshot 基础字段结构 */
function isRepoSnapshotLike(raw: unknown): raw is RepoSnapshot {
  if (raw === null || typeof raw !== 'object' || Array.isArray(raw)) {
    return false;
  }
  const repoId: unknown = Reflect.get(raw, 'repoId');
  const worktreePath: unknown = Reflect.get(raw, 'worktreePath');
  const gitDirPath: unknown = Reflect.get(raw, 'gitDirPath');
  const stateVersion: unknown = Reflect.get(raw, 'stateVersion');
  const indexVersion: unknown = Reflect.get(raw, 'indexVersion');
  const headKind: unknown = Reflect.get(raw, 'headKind');
  const operationKind: unknown = Reflect.get(raw, 'operationKind');
  const conflictedPaths: unknown = Reflect.get(raw, 'conflictedPaths');
  const files: unknown = Reflect.get(raw, 'files');
  const allowedActions: unknown = Reflect.get(raw, 'allowedActions');
  return (
    typeof repoId === 'string' &&
    repoId.trim().length > 0 &&
    typeof worktreePath === 'string' &&
    typeof gitDirPath === 'string' &&
    typeof stateVersion === 'number' &&
    Number.isSafeInteger(stateVersion) &&
    typeof indexVersion === 'number' &&
    Number.isSafeInteger(indexVersion) &&
    typeof headKind === 'string' &&
    typeof operationKind === 'string' &&
    Array.isArray(conflictedPaths) &&
    Array.isArray(files) &&
    allowedActions !== null &&
    typeof allowedActions === 'object' &&
    !Array.isArray(allowedActions)
  );
}

/**
 * 解析并强校验后端返回的窗口绑定仓库初始快照响应：
 * - `null` 或 `undefined` 表示当前窗口尚未绑定仓库（安全回退空仓态）；
 * - 非空对象必须严格包含 `windowLabel`、`repoId` 与 `snapshot`，且 `snapshot.repoId === repoId`。
 */
export function parseWindowBoundRepoSnapshotResponse(
  raw: unknown,
): WindowBoundRepoSnapshot | null {
  if (raw === null || raw === undefined) {
    return null;
  }
  if (typeof raw !== 'object' || Array.isArray(raw)) {
    const err: CommandError = {
      code: 'InvalidInput',
      message: '窗口绑定仓库初始快照响应结构非法。',
      retryable: false,
      details: { reason: 'invalid_bound_repo_snapshot_payload' },
    };
    throw err;
  }
  const rawWindowLabel: unknown = Reflect.get(raw, 'windowLabel');
  const rawRepoId: unknown = Reflect.get(raw, 'repoId');
  const rawSnapshot: unknown = Reflect.get(raw, 'snapshot');
  if (
    typeof rawWindowLabel !== 'string' ||
    rawWindowLabel.trim().length === 0 ||
    typeof rawRepoId !== 'string' ||
    rawRepoId.trim().length === 0 ||
    !isRepoSnapshotLike(rawSnapshot) ||
    rawSnapshot.repoId !== rawRepoId
  ) {
    const err: CommandError = {
      code: 'InvalidInput',
      message: '窗口绑定仓库初始快照缺少有效 windowLabel/repoId 或快照归属不一致。',
      retryable: false,
      details: { reason: 'invalid_bound_repo_snapshot_fields' },
    };
    throw err;
  }
  return {
    windowLabel: rawWindowLabel.trim(),
    repoId: rawRepoId,
    snapshot: rawSnapshot,
  };
}
