<script module lang="ts">
  // 纯逻辑已按职责拆分至同级 .ts 模块，此处保留原具名导出与模块作用域绑定
  import * as __mod_workingCopySplitModel from './workingCopySplitModel';
  import type {
    WorkingCopyDragScope,
    WorkingCopyDragSessionMeta,
    WorkingCopyDragCancelReason,
    ComposerRatioBounds,
    WorkingCopySplitProps,
    SplitterPointerEventLike,
    SplitterKeyEventLike,
    SplitterWindowTargetLike,
    SplitterElementCaptureLike,
    WorkingCopySplitDragControllerOptions,
    WorkingCopySplitDragController,
  } from './workingCopySplitModel';
  import * as __mod_workingCopySplitDrag from './workingCopySplitDrag';
  export const DEFAULT_COMPOSER_RATIO = __mod_workingCopySplitModel.DEFAULT_COMPOSER_RATIO;
  export const MIN_COMPOSER_RATIO = __mod_workingCopySplitModel.MIN_COMPOSER_RATIO;
  export const MAX_COMPOSER_RATIO = __mod_workingCopySplitModel.MAX_COMPOSER_RATIO;
  export const DEFAULT_MIN_FILES_HEIGHT = __mod_workingCopySplitModel.DEFAULT_MIN_FILES_HEIGHT;
  export const DEFAULT_MIN_COMPOSER_HEIGHT = __mod_workingCopySplitModel.DEFAULT_MIN_COMPOSER_HEIGHT;
  export const DEFAULT_KEYBOARD_STEP = __mod_workingCopySplitModel.DEFAULT_KEYBOARD_STEP;
  export const RATIO_CHANGE_EPSILON = __mod_workingCopySplitModel.RATIO_CHANGE_EPSILON;
  export const hasEffectiveRatioChanged = __mod_workingCopySplitModel.hasEffectiveRatioChanged;
  const normalizeDragScope = __mod_workingCopySplitModel.normalizeDragScope;
  export const resolveComposerRatioBounds = __mod_workingCopySplitModel.resolveComposerRatioBounds;
  export const clampComposerRatio = __mod_workingCopySplitModel.clampComposerRatio;
  export const ratioToAriaPercent = __mod_workingCopySplitModel.ratioToAriaPercent;
  export const computeComposerRatioFromPointerDelta = __mod_workingCopySplitModel.computeComposerRatioFromPointerDelta;
  export const resolveSplitterKeyRatio = __mod_workingCopySplitModel.resolveSplitterKeyRatio;
  export const createWorkingCopySplitDragController = __mod_workingCopySplitDrag.createWorkingCopySplitDragController;
  export type {
    WorkingCopyDragScope,
    WorkingCopyDragSessionMeta,
    WorkingCopyDragCancelReason,
    ComposerRatioBounds,
    WorkingCopySplitProps,
    SplitterPointerEventLike,
    SplitterKeyEventLike,
    SplitterWindowTargetLike,
    SplitterElementCaptureLike,
    WorkingCopySplitDragControllerOptions,
    WorkingCopySplitDragController,
  };
</script>

<script lang="ts">
  // Working Copy 中栏上下可拖拽分割容器（顶部可选状态横幅 + 提交面板 + 水平分隔条 + 变更文件列表）
  import { onDestroy, untrack } from 'svelte';

  let {
    banner,
    files,
    composer,
    splitterGrip,
    ratio = DEFAULT_COMPOSER_RATIO,
    repoId = null,
    selectionGeneration = 0,
    minFilesHeight = DEFAULT_MIN_FILES_HEIGHT,
    minComposerHeight = DEFAULT_MIN_COMPOSER_HEIGHT,
    onRatioChange,
    onCommitRatio,
    onCancelDrag,
    keyboardStep = DEFAULT_KEYBOARD_STEP,
  }: WorkingCopySplitProps = $props();

  let overrideRatio = $state<number | null>(null);
  let isDragging = $state<boolean>(false);
  let splitBodyEl = $state<HTMLDivElement | null>(null);
  let splitterEl = $state<HTMLDivElement | null>(null);
  let measuredBodyHeight = $state<number>(0);
  let measuredSplitterHeight = $state<number>(0);

  let trackedPropRatio: number | undefined = undefined;
  let trackedScopeKey: string | undefined = undefined;

  const resolvedMinFilesHeight = $derived<number>(
    typeof minFilesHeight === 'number' &&
      Number.isFinite(minFilesHeight) &&
      minFilesHeight >= 0
      ? Math.round(minFilesHeight)
      : DEFAULT_MIN_FILES_HEIGHT,
  );

  const resolvedMinComposerHeight = $derived<number>(
    typeof minComposerHeight === 'number' &&
      Number.isFinite(minComposerHeight) &&
      minComposerHeight >= 0
      ? Math.round(minComposerHeight)
      : DEFAULT_MIN_COMPOSER_HEIGHT,
  );

  const currentScope = $derived<WorkingCopyDragScope>(
    normalizeDragScope({ repoId, selectionGeneration }),
  );

  const ratioBounds = $derived<ComposerRatioBounds>(
    resolveComposerRatioBounds(
      measuredBodyHeight,
      resolvedMinComposerHeight,
      resolvedMinFilesHeight,
      measuredSplitterHeight,
    ),
  );

  const isScrollableFallback = $derived<boolean>(ratioBounds.isInsufficientHeight);

  const clampedPropRatio = $derived<number>(
    clampComposerRatio(
      ratio,
      measuredBodyHeight,
      resolvedMinComposerHeight,
      resolvedMinFilesHeight,
      measuredSplitterHeight,
    ),
  );
  const effectiveRatio = $derived<number>(
    clampComposerRatio(
      overrideRatio ?? clampedPropRatio,
      measuredBodyHeight,
      resolvedMinComposerHeight,
      resolvedMinFilesHeight,
      measuredSplitterHeight,
    ),
  );
  const ariaValueNow = $derived<number>(Math.round(effectiveRatio * 100));
  const ariaValueMin = $derived<number>(Math.round(ratioBounds.minRatio * 100));
  const ariaValueMax = $derived<number>(Math.round(ratioBounds.maxRatio * 100));

  const splitBodyStyle = $derived<string>(
    measuredSplitterHeight > 0
      ? `--working-copy-composer-ratio: ${effectiveRatio}; --working-copy-composer-min-height: ${resolvedMinComposerHeight}px; --working-copy-files-min-height: ${resolvedMinFilesHeight}px; --working-copy-splitter-height: ${Math.round(measuredSplitterHeight)}px;`
      : `--working-copy-composer-ratio: ${effectiveRatio}; --working-copy-composer-min-height: ${resolvedMinComposerHeight}px; --working-copy-files-min-height: ${resolvedMinFilesHeight}px;`,
  );

  function readSplitBodyHeight(): number {
    if (splitBodyEl === null) {
      return 0;
    }
    const rect = splitBodyEl.getBoundingClientRect();
    return Number.isFinite(rect.height) && rect.height > 0 ? rect.height : 0;
  }

  function readSplitterHeight(): number {
    if (splitterEl === null) {
      return 0;
    }
    const rect = splitterEl.getBoundingClientRect();
    return Number.isFinite(rect.height) && rect.height > 0 ? rect.height : 0;
  }

  function syncMeasuredHeights(): void {
    measuredBodyHeight = readSplitBodyHeight();
    measuredSplitterHeight = readSplitterHeight();
  }

  // 实时监测容器与分隔条高度，窗口缩小或恢复比例时立即重算钳位并在高度不足时启用滚动退路
  $effect(() => {
    const body = splitBodyEl;
    const splitter = splitterEl;
    if (body === null) {
      return;
    }

    syncMeasuredHeights();

    let observer: ResizeObserver | null = null;
    if (typeof ResizeObserver !== 'undefined') {
      observer = new ResizeObserver(() => {
        syncMeasuredHeights();
      });
      observer.observe(body);
      if (splitter !== null) {
        observer.observe(splitter);
      }
    }

    const handleWindowResize = (): void => {
      syncMeasuredHeights();
    };
    if (typeof window !== 'undefined') {
      window.addEventListener('resize', handleWindowResize);
    }

    return () => {
      observer?.disconnect();
      if (typeof window !== 'undefined') {
        window.removeEventListener('resize', handleWindowResize);
      }
    };
  });

  // 切仓或仓库选择代次变化时立即取消进行中的旧拖动会话并清零本地覆盖比例
  $effect(() => {
    const scope = currentScope;
    const incomingRatio = ratio;
    const nextScopeKey = `${scope.repoId ?? '__none__'}#${scope.selectionGeneration}`;
    untrack(() => {
      if (trackedScopeKey === undefined) {
        trackedScopeKey = nextScopeKey;
        return;
      }
      if (nextScopeKey !== trackedScopeKey) {
        trackedScopeKey = nextScopeKey;
        dragController.cancel('repo_switch');
        overrideRatio = null;
        trackedPropRatio = incomingRatio;
      }
    });
  });

  // 外部受控 ratio 变更（例如切仓恢复或重启还原）且当前不在拖拽中时，立即同步受控值
  $effect(() => {
    const incomingPropRatio = ratio;
    const draggingNow = isDragging;
    untrack(() => {
      if (trackedPropRatio === undefined) {
        trackedPropRatio = incomingPropRatio;
        return;
      }
      if (!draggingNow && incomingPropRatio !== trackedPropRatio) {
        trackedPropRatio = incomingPropRatio;
        overrideRatio = null;
      }
    });
  });

  // 指针拖拽期间监听全局 Escape 键，允许用户随时取消拖拽并严格恢复拖拽前的原始持久化比例
  $effect(() => {
    if (!isDragging || typeof window === 'undefined') {
      return;
    }
    const handleEscapeKeyDown = (event: KeyboardEvent): void => {
      if (event.key !== 'Escape') {
        return;
      }
      event.preventDefault();
      dragController.cancel('escape');
    };
    window.addEventListener('keydown', handleEscapeKeyDown);
    return () => {
      window.removeEventListener('keydown', handleEscapeKeyDown);
    };
  });

  const dragController = createWorkingCopySplitDragController({
    getCurrentRatio: () => effectiveRatio,
    getPersistedRatio: () => ratio,
    getContainerHeight: () => readSplitBodyHeight(),
    getSplitterHeight: () => readSplitterHeight(),
    getMinComposerHeight: () => resolvedMinComposerHeight,
    getMinFilesHeight: () => resolvedMinFilesHeight,
    getScope: () => currentScope,
    getCaptureElement: () => splitterEl,
    onDraggingChange: (dragging) => {
      isDragging = dragging;
      if (!dragging) {
        // 拖拽结束先清零本地预览；若发生真实位移，随后的 onCommitRatio 会写入新比例；无实际位移或取消则自然回落受控比例
        overrideRatio = null;
      }
    },
    onRatioChange: (nextRatio, session) => {
      overrideRatio = nextRatio;
      onRatioChange?.(nextRatio, session);
    },
    onCommitRatio: (finalRatio, session) => {
      overrideRatio = finalRatio;
      onCommitRatio?.(finalRatio, session);
    },
    onCancelDrag: (reason, session, initialRatio) => {
      overrideRatio = null;
      onCancelDrag?.(reason, session, initialRatio);
    },
  });

  function handlePointerDown(event: PointerEvent): void {
    syncMeasuredHeights();
    dragController.start(event);
  }

  function handleKeyDown(event: KeyboardEvent): void {
    if (isDragging && event.key === 'Escape') {
      event.preventDefault();
      dragController.cancel('escape');
      return;
    }
    syncMeasuredHeights();
    const containerHeight = readSplitBodyHeight();
    const splitterHeight = readSplitterHeight();
    // 使用与 resolveSplitterKeyRatio 相同口径的当前实测容器钳位渲染比例，消除响应式批处理滞后
    const currentEffectiveRatio = clampComposerRatio(
      overrideRatio ?? ratio,
      containerHeight,
      resolvedMinComposerHeight,
      resolvedMinFilesHeight,
      splitterHeight,
    );
    const nextRatio = resolveSplitterKeyRatio(currentEffectiveRatio, event, {
      step: keyboardStep,
      containerHeight,
      splitterHeight,
      minComposerHeight: resolvedMinComposerHeight,
      minFilesHeight: resolvedMinFilesHeight,
    });
    if (nextRatio === null) {
      return;
    }
    event.preventDefault();
    // 与指针拖拽保持同一持久化语义：触碰上下边界且实际渲染比例无变化时，跳过 overrideRatio 更新与持久化提交（P2-R4-05）
    if (!hasEffectiveRatioChanged(currentEffectiveRatio, nextRatio)) {
      return;
    }
    overrideRatio = nextRatio;
    const session: WorkingCopyDragSessionMeta = {
      ...currentScope,
      pointerId: -1,
    };
    onRatioChange?.(nextRatio, session);
    onCommitRatio?.(nextRatio, session);
  }

  function handleDoubleClick(): void {
    overrideRatio = DEFAULT_COMPOSER_RATIO;
    onRatioChange?.(DEFAULT_COMPOSER_RATIO);
    onCommitRatio?.(DEFAULT_COMPOSER_RATIO);
  }

  onDestroy(() => {
    dragController.dispose();
  });
</script>

<div class="working-copy-split" data-testid="working-copy-split">
  {#if banner}
    <section
      class="working-copy-banner-slot"
      data-testid="working-copy-banner-slot"
      aria-label="仓库状态横幅"
    >
      {@render banner()}
    </section>
  {/if}

  <div
    class={['working-copy-split-body', isScrollableFallback && 'is-scrollable-fallback']}
    data-testid="working-copy-split-body"
    data-scrollable-fallback={isScrollableFallback ? 'true' : 'false'}
    style={splitBodyStyle}
    {@attach (node) => { splitBodyEl = node; return () => { splitBodyEl = null; }; }}
  >
    <section
      class="working-copy-composer-slot"
      data-testid="working-copy-composer-slot"
      data-focus-scope="composer"
      aria-label="提交信息与 AI 生成面板"
    >
      {@render composer()}
    </section>

    <div
      {@attach (node) => { splitterEl = node; return () => { splitterEl = null; }; }}
      class={['working-copy-splitter', isDragging && 'is-dragging']}
      role="separator"
      aria-orientation="horizontal"
      aria-label="调整提交面板与变更文件列表高度比例"
      aria-valuenow={ariaValueNow}
      aria-valuemin={ariaValueMin}
      aria-valuemax={ariaValueMax}
      tabindex={0}
      data-testid="working-copy-splitter"
      onpointerdown={handlePointerDown}
      onkeydown={handleKeyDown}
      ondblclick={handleDoubleClick}
    >
      {@render splitterGrip?.()}
    </div>

    <section
      class="working-copy-files-slot"
      data-testid="working-copy-files-slot"
      data-focus-scope="file_list"
      aria-label="变更文件列表"
    >
      {@render files()}
    </section>
  </div>
</div>

<style>
  .working-copy-split {
    display: flex;
    flex-direction: column;
    height: 100%;
    width: 100%;
    min-height: 0;
    overflow: hidden;
    background: var(--bg-panel);
    color: var(--text-primary);
  }

  .working-copy-banner-slot {
    flex-shrink: 0;
    border-bottom: var(--space-hairline) solid var(--border-subtle);
    background: var(--bg-surface);
  }

  .working-copy-split-body {
    display: flex;
    flex-direction: column;
    flex: 1;
    min-height: 0;
    overflow: hidden;
  }

  .working-copy-split-body.is-scrollable-fallback {
    overflow-y: auto;
  }

  .working-copy-composer-slot {
    flex: 0 0
      calc(
        (100% - var(--working-copy-splitter-height, var(--splitter-size))) *
          var(--working-copy-composer-ratio)
      );
    min-height: var(--working-copy-composer-min-height, var(--composer-min-height));
    display: flex;
    flex-direction: column;
    overflow-x: hidden;
    overflow-y: auto;
    overscroll-behavior: contain;
    background: var(--bg-panel);
  }

  .working-copy-split-body.is-scrollable-fallback .working-copy-composer-slot {
    flex: 0 0 var(--working-copy-composer-min-height, var(--composer-min-height));
  }

  .working-copy-splitter {
    position: relative;
    flex-shrink: 0;
    display: flex;
    align-items: center;
    justify-content: center;
    min-height: var(--splitter-size);
    padding: var(--space-half) 0;
    background: var(--bg-surface);
    border-top: var(--space-hairline) solid var(--splitter-color);
    border-bottom: var(--space-hairline) solid var(--splitter-color);
    cursor: row-resize;
    touch-action: none;
    user-select: none;
    -webkit-user-select: none;
    outline: none;
  }

  .working-copy-splitter:hover,
  .working-copy-splitter.is-dragging {
    background: var(--bg-surface-hover);
    border-top-color: var(--accent-primary);
    border-bottom-color: var(--accent-primary);
  }

  .working-copy-splitter:focus-visible {
    box-shadow: var(--focus-ring);
    border-top-color: var(--accent-primary);
    border-bottom-color: var(--accent-primary);
  }

  .working-copy-files-slot {
    flex: 1 1 0%;
    min-height: var(--working-copy-files-min-height, 0);
    display: flex;
    flex-direction: column;
    overflow: hidden;
    background: var(--bg-panel);
  }

  .working-copy-split-body.is-scrollable-fallback .working-copy-files-slot {
    flex: 1 0 var(--working-copy-files-min-height, 0);
    overflow-y: auto;
  }
</style>
