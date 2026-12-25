// 窗口、三栏与 Working Copy 上下分割布局状态模块入口（保持原有具名导出）

export * from './layout/types';
export { validateLayoutOwnership } from './layout/ownership';
export { sanitizeLayoutSnapshot } from './layout/sanitize';
export {
  clampWindowToVisibleDisplays,
  computeThreeColumnRatiosFromDrag,
  computeVerticalSplitterAriaBounds,
} from './layout/geometry';
export { createDefaultLayoutPersistenceAdapter } from './layout/adapter';
export * from './layout/store.svelte';
