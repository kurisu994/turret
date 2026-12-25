// 布局 Store 的公共常量与模型类型

import type { CommandError, LayoutSnapshot, WindowKind } from '$lib/ipc';

/** Working Copy 提交面板最小高度占比 */
export const WORKING_COPY_COMPOSER_MIN_RATIO = 0.15;

/** Working Copy 提交面板最大高度占比 */
export const WORKING_COPY_COMPOSER_MAX_RATIO = 0.75;

/** Working Copy 提交面板默认高度占比 */
export const DEFAULT_WORKING_COPY_COMPOSER_RATIO = 0.28;

/** 主窗口最小逻辑高度（像素） */
export const MIN_WINDOW_HEIGHT = 560;

/** 窗口标题栏必须保持可见可操作的最小逻辑宽度（像素） */
export const MIN_VISIBLE_TITLEBAR_WIDTH = 200;

/** 窗口标题栏必须保持可见可操作的最小逻辑高度（像素） */
export const MIN_VISIBLE_TITLEBAR_HEIGHT = 48;


/** 可见显示器工作区逻辑矩形描述 */
export interface DisplayRect {
  displayId: string;
  x: number;
  y: number;
  width: number;
  height: number;
  scaleFactor: number;
  isPrimary?: boolean;
}

/** 带多窗口并发归属元数据（writerId / writeEpoch / expectedBase*）与可选快照来源 DPI 的布局快照扩展类型（与只读 LayoutSnapshot 双向兼容） */
export interface VersionedLayoutSnapshot extends LayoutSnapshot {
  /** 可选记录保存该快照时的来源显示器缩放因子（缺省表示未记录来源 DPI，恢复时保持逻辑尺寸不变，10I P1-08） */
  sourceScaleFactor?: number;
}

/** 指定作用域已确认（已加载采纳或保存真正落盘成功）的布局读取基线版本三元组（P0-10） */
export interface LayoutConfirmedBaseline {
  writerId: string | null;
  writeEpoch: number;
  writeSequence: number;
}

/** 布局持久化过期写入冲突详情（发生 StaleState 时立即暂停该作用域写入，禁止自动重编号覆盖） */
export interface LayoutStaleConflictInfo {
  scopeKey: string;
  repoId: string | null;
  windowKind: WindowKind;
  localWriterId: string;
  localWriteEpoch: number;
  localWriteSequence: number;
  existingWriterId: string | null;
  existingWriteEpoch: number | null;
  existingWriteSequence: number | null;
  error: CommandError;
}

/** 布局快照持久化适配器（默认走 Tauri IPC，非 Tauri 预览降级内存存储） */
export interface LayoutPersistenceAdapter {
  load(repoId: string | null, windowKind: WindowKind): Promise<VersionedLayoutSnapshot>;
  save(layout: VersionedLayoutSnapshot): Promise<void>;
}

/** 布局快照校验与净化结果 */
export interface SanitizeLayoutResult {
  snapshot: VersionedLayoutSnapshot;
  hadInvalidValues: boolean;
  reasons: string[];
}

/** 布局快照校验与净化可选项 */
export interface SanitizeLayoutOptions {
  /** 当前实时视口宽度（用于按实时可用宽度而非旧快照宽度校验三栏最小列宽） */
  referenceViewportWidth?: number;
}

/** 布局快照归属字段校验结果（P1-02） */
export interface LayoutOwnershipValidationResult {
  valid: boolean;
  reason: string | null;
}

/** 垂直分隔线 ARIA 约束范围（P2-01） */
export interface VerticalSplitterAriaBounds {
  valueNow: number;
  valueMin: number;
  valueMax: number;
}

/** 多屏钳位与跨缩放换算可选项 */
export interface ClampWindowOptions {
  sourceScaleFactor?: number;
}

/** 创建布局状态 Store 的配置选项 */
export interface LayoutStoreOptions {
  adapter?: LayoutPersistenceAdapter;
  windowKind?: WindowKind;
  initialViewportWidth?: number;
  debounceMs?: number;
  /** 可选显式指定多窗口并发写入方唯一标识（缺省自动生成全局唯一 writerId） */
  writerId?: string;
}

/** 三栏垂直分隔线标识 */
export type VerticalSplitterKind = 'left-center' | 'center-right';

/** 三栏分隔线拖动换算结果 */
export interface ThreeColumnDragResult {
  sidebarRatio: number;
  middleRatio: number;
  rightRatio: number;
  sidebarWidth: number;
  middleWidth: number;
  rightWidth: number;
}

/** 窗口几何边界局部更新载荷 */
export type WindowBoundsUpdate = Partial<
  Pick<LayoutSnapshot, 'displayId' | 'x' | 'y' | 'width' | 'height'>
>;
