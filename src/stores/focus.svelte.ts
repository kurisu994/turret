// 三栏焦点链、动作裁决与侧边栏导航模块入口（保持原有具名导出）

export {
  PRIMARY_PANE_ORDER,
  DEFAULT_FOCUS_DELIVERED_WAVES,
  EMPTY_ALLOWED_ACTIONS,
  SIDEBAR_SECTION_ORDER,
  SIDEBAR_SECTION_TITLES,
} from './focus/types';
export type {
  KeyboardPlatform,
  PrimaryPaneScope,
  FocusablePaneTarget,
  SidebarTreeDomRoot,
  SidebarSectionId,
  SidebarItemKind,
  SidebarSelectionItem,
  SidebarBranchInput,
  SidebarRemoteInput,
  SidebarTagInput,
  SidebarSubmoduleInput,
  SidebarBranchFolderNode,
  SidebarBranchLeafNode,
  SidebarBranchTreeNode,
  SidebarTreeInput,
  SidebarVisibleNode,
  SidebarKeyActionResult,
  KeyboardEventLike,
  KeyboardInput,
  ActionCapabilityContext,
  ActionContextDisableReason,
  MenuActionDisableReason,
  KeyboardResolutionOutcome,
  KeyboardActionResolution,
  DeliveredWavesOption,
  ResolveKeyboardActionOptions,
  CopyTarget,
  CopyTargetStateInput,
  MenuActionAvailability,
  MenuAvailabilityOptions,
  RepoFocusFlags,
  SyncRepoSnapshotOptions,
  InFlightActionSnapshot,
  FocusKeyboardDispatchResult,
  StoreResolveKeyboardOptions,
  CreateFocusStoreOptions,
} from './focus/types';
export * from './focus/keyboard';
export * from './focus/copy-target';
export * from './focus/sidebar-tree';
export * from './focus/sidebar-navigation';
export * from './focus/store.svelte';
