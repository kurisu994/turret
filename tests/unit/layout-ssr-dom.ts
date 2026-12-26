// 真实生产 Svelte 组件 SSR 静态 DOM 树提取器（P2-05）：
// 通过 svelte/server 渲染真实生产模板并解析完整元素树（含真实标签、属性、父子链与相邻兄弟关系），
// 彻底消除手工拼装静态 DOM 与真实 Svelte 模板之间的结构漂移。

import fs from 'node:fs';
import path from 'node:path';
import type { Snippet } from 'svelte';
import { render } from 'svelte/server';
import type { RepoSnapshot } from '$lib/ipc';
import type { RefTreeSnapshot } from '$lib/ipc_m11';
import { createDraftStore } from '$stores/draft.svelte';
import SidebarDetachedHead from '../../src/components/sidebar/SidebarDetachedHead.svelte';
import { resolveSidebarDetachedHeadInfo } from '../../src/components/sidebar/detached-head-model';
import Toolbar from '../../src/components/toolbar/Toolbar.svelte';
import AiControls from '../../src/components/working-copy/AiControls.svelte';
import Composer from '../../src/components/working-copy/Composer.svelte';
import WorkingCopySplit from '../../src/components/working-copy/WorkingCopySplit.svelte';
import {
  findStaticNodeByClass,
  findStaticNodeByTestId,
  parseSsrHtmlToStaticDomTree,
  type StaticDomNode,
  type StaticDomScopeRule,
} from './css-static-cascade';

interface SsrSnippetRendererLike {
  push: (chunk: string) => void;
}

/** 构造与 Svelte 5 svelte/server 兼容的无参 SSR Snippet（零双重类型断言） */
function createSsrRawHtmlSnippet(html: string): Snippet<[]> {
  const fn: unknown = (renderer: SsrSnippetRendererLike) => {
    renderer.push(html);
  };
  return fn as Snippet<[]>;
}

/** 从树中查找必选节点，缺失时抛出明确中文错误以防模板变更被静默掩盖 */
function requireStaticNode(
  node: StaticDomNode | null,
  description: string,
): StaticDomNode {
  if (node === null) {
    throw new Error(`真实 SSR 渲染结果中未找到预期静态节点：${description}`);
  }
  return node;
}

/** 读取仓库根目录下的 App.svelte 默认源码 */
const REPO_ROOT = path.resolve(import.meta.dirname, '../..');
const DEFAULT_APP_SVELTE_SRC = fs.readFileSync(
  path.join(REPO_ROOT, 'src/App.svelte'),
  'utf8',
);

/** 从真实 App.svelte 源码提取 {#snippet composer()} 外层 .composer-slot 与 .composer-ai-slot 起始标签 */
function extractAppComposerSlotWrapperTags(appSvelteSrc: string): {
  composerSlotOpenTag: string;
  aiSlotOpenTag: string;
} {
  const composerSlotMatch =
    /<section\b[^>]*class="[^"]*\bcomposer-slot\b[^"]*"[^>]*>/i.exec(appSvelteSrc);
  const aiSlotMatch =
    /<div\b[^>]*class="[^"]*\bcomposer-ai-slot\b[^"]*"[^>]*>/i.exec(appSvelteSrc);
  if (!composerSlotMatch) {
    throw new Error('App.svelte 模板中未找到 .composer-slot 容器起始标签');
  }
  if (!aiSlotMatch) {
    throw new Error('App.svelte 模板中未找到 .composer-ai-slot 容器起始标签');
  }
  return {
    composerSlotOpenTag: composerSlotMatch[0],
    aiSlotOpenTag: aiSlotMatch[0],
  };
}

/** 构造静态验证专用的隔离仓库快照夹具（不涉及真实磁盘与用户数据） */
function makeFixtureSnapshot(repoId: string): RepoSnapshot {
  return {
    repoId,
    worktreePath: `/tmp/turret-ssr-fixture/${repoId}`,
    gitDirPath: `/tmp/turret-ssr-fixture/${repoId}/.git`,
    stateVersion: 2,
    indexVersion: 2,
    headKind: 'Normal',
    headBranch: 'main',
    headOid: 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa',
    operationKind: 'None',
    operationStep: null,
    operationTotal: null,
    conflictCount: 0,
    conflictedPaths: [],
    files: [
      {
        repoPath: 'src/index.ts',
        displayPath: 'src/index.ts',
        indexStatus: 'Modified',
        worktreeStatus: 'Unmodified',
        oldPath: null,
        isConflicted: false,
      },
    ],
    allowedActions: {
      hasStagedChanges: true,
      canCommit: true,
      canStage: true,
      canUnstage: true,
      canContinueOperation: false,
      canSkipOperation: false,
      canAbortOperation: false,
      canCreateBranchAtHead: true,
    },
  };
}

function makeFixtureRefTree(repoId: string): RefTreeSnapshot {
  return {
    repoId,
    stateVersion: 2,
    headRef: 'refs/heads/main',
    headOid: 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa',
    dirty: true,
    lastFetchTimestampMs: null,
    localBranches: [
      {
        fullName: 'refs/heads/main',
        shortName: 'main',
        kind: 'LocalBranch',
        targetOid: 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa',
        isHead: true,
        upstreamFullName: 'refs/remotes/origin/main',
        aheadBehind: { ahead: 3, behind: 2, diverged: true },
        remoteName: 'origin',
      },
    ],
    remoteBranches: [],
    tags: [],
  };
}

/** 真实 WorkingCopySplit + App(.composer-slot) + Composer + ComposerFormFields 的 SSR 静态 DOM 树 */
export interface ComposerSsrDomTree {
  htmlNode: StaticDomNode;
  splitSlotNode: StaticDomNode;
  composerSlotNode: StaticDomNode;
  rootNode: StaticDomNode;
  formNode: StaticDomNode;
  scrollBodyNode: StaticDomNode;
  draftSectionNode: StaticDomNode;
  bodyExpandedNode: StaticDomNode;
  actionDockNode: StaticDomNode;
  commitBtnNode: StaticDomNode;
  auxPanelsNode: StaticDomNode;
}

/** 真实 WorkingCopySplit + App(.composer-slot > .composer-ai-slot) + AiControls（含 cancel_failed 与 error 双状态）的 SSR 静态 DOM 树 */
export interface AiControlsSsrDomTree {
  htmlNode: StaticDomNode;
  composerSlotNode: StaticDomNode;
  appSlotNode: StaticDomNode;
  aiRootNode: StaticDomNode;
  retryRowNode: StaticDomNode;
  retryBtnNode: StaticDomNode;
  errorBannerNode: StaticDomNode;
}

/** 真实 Toolbar 组合组件（含 RepoSummary / ActionGroup / SyncPullSplitButton / Push / ActivityToggle）的 SSR 静态 DOM 树 */
export interface ToolbarSsrDomTree {
  htmlNode: StaticDomNode;
  toolbarRootNode: StaticDomNode;
  repoSummaryNode: StaticDomNode;
  actionGroupNode: StaticDomNode;
  collapsibleLabelNode: StaticDomNode;
  m11cControlsNode: StaticDomNode;
  pullStrategyChipNode: StaticDomNode;
  activityAreaNode: StaticDomNode;
  activityToggleBtnNode: StaticDomNode;
  activityIdleLabelNode: StaticDomNode;
}

/** 真实 SidebarDetachedHead 组件的 SSR 静态 DOM 树 */
export interface DetachedHeadSsrDomTree {
  htmlNode: StaticDomNode;
  hostNode: StaticDomNode;
  cardNode: StaticDomNode;
  triggerNode: StaticDomNode;
  iconNode: StaticDomNode;
  badgesNode: StaticDomNode;
  labelNode: StaticDomNode;
}

const COMPOSER_SCOPE_RULES: readonly StaticDomScopeRule[] = [
  {
    componentScope: 'App',
    match: ({ classes }) =>
      classes.includes('composer-slot') || classes.includes('composer-ai-slot'),
  },
  {
    componentScope: 'Composer',
    match: ({ classes }) =>
      classes.includes('composer-root') || classes.includes('composer-aux-panels'),
  },
  {
    componentScope: 'ComposerFormFields',
    match: ({ classes }) =>
      classes.includes('composer-scroll-body') ||
      classes.includes('composer-action-dock'),
  },
  {
    componentScope: 'AiControls',
    match: ({ classes }) => classes.includes('ai-controls'),
  },
];

const TOOLBAR_SCOPE_RULES: readonly StaticDomScopeRule[] = [
  {
    componentScope: 'ToolbarRepoSummary',
    match: ({ classes }) => classes.includes('toolbar-repo-summary'),
  },
  {
    componentScope: 'ToolbarActionGroup',
    match: ({ classes }) => classes.includes('toolbar-action-group'),
  },
  {
    componentScope: 'Branch',
    match: ({ classes }) => classes.includes('toolbar-branch-root'),
  },
  {
    componentScope: 'Sync',
    match: ({ classes }) => classes.includes('toolbar-sync-root'),
  },
  {
    componentScope: 'SyncPullSplitButton',
    match: ({ classes }) => classes.includes('sync-pull-split'),
  },
  {
    componentScope: 'Push',
    match: ({ classes }) => classes.includes('toolbar-push-root'),
  },
  {
    componentScope: 'ToolbarActivityToggle',
    match: ({ classes }) => classes.includes('toolbar-activity-area'),
  },
];

/** 渲染真实 Composer（同时激活 AI 预览、Hook 诊断、展开正文与操作底栏）并包裹在真实 App(.composer-slot) 与 WorkingCopySplit 中 */
function buildComposerSsrHtml(): string {
  const repoId = 'repo-ssr-composer-layout';
  const snap = makeFixtureSnapshot(repoId);
  const store = createDraftStore({ repoId, indexVersion: snap.indexVersion });
  try {
    store.setSubject('feat: 真实 SSR 提交区静态约束检查');
    store.appendHookLog('pre-commit: hook 诊断输出');
    store.beginAiStream({
      requestId: 'req-ssr-composer',
      operationId: 'op-ssr-composer',
      repoId,
      indexVersion: snap.indexVersion,
      draftRevision: store.draftRevision,
    });
    store.applyStreamFrame({
      kind: 'delta',
      requestId: 'req-ssr-composer',
      operationId: 'op-ssr-composer',
      seq: 1,
      chunk: 'feat: AI 建议标题\n\n详细说明',
    });
    const composerHtml = render(Composer, {
      props: {
        store,
        snapshot: snap,
        defaultBodyExpanded: true,
      },
    }).body;
    const { composerSlotOpenTag } =
      extractAppComposerSlotWrapperTags(DEFAULT_APP_SVELTE_SRC);
    const wrappedComposerSlotHtml = `${composerSlotOpenTag}${composerHtml}</section>`;
    return render(WorkingCopySplit, {
      props: {
        ratio: 0.28,
        composer: createSsrRawHtmlSnippet(wrappedComposerSlotHtml),
        files: createSsrRawHtmlSnippet('<div class="file-list-slot"></div>'),
      },
    }).body;
  } finally {
    store.dispose();
  }
}

/** 渲染真实 AiControls（cancel_failed 真实态 + error 真实态）并包裹在真实 App(.composer-slot > .composer-ai-slot) 与 WorkingCopySplit 中 */
async function buildAiControlsSsrHtmlPair(): Promise<{
  cancelFailedWrappedHtml: string;
  errorWrappedHtml: string;
}> {
  const { composerSlotOpenTag, aiSlotOpenTag } =
    extractAppComposerSlotWrapperTags(DEFAULT_APP_SVELTE_SRC);

  const wrapInSplitAndApp = (aiHtml: string): string => {
    const wrapped = `${composerSlotOpenTag}${aiSlotOpenTag}${aiHtml}</div></section>`;
    return render(WorkingCopySplit, {
      props: {
        ratio: 0.28,
        composer: createSsrRawHtmlSnippet(wrapped),
        files: createSsrRawHtmlSnippet('<div class="file-list-slot"></div>'),
      },
    }).body;
  };

  // 1. 真实 cancel_failed 状态（确保 section.ai-controls 带有真实 data-cancel-phase="cancel_failed" 及 .ai-hint-row 重试取消行）
  let notifyDispatched!: () => void;
  const dispatchedPromise = new Promise<void>((resolve) => {
    notifyDispatched = resolve;
  });
  const cancelFailRepoId = 'repo-ssr-ai-cancel-failed';
  const cancelFailSnap = makeFixtureSnapshot(cancelFailRepoId);
  const cancelFailedStore = createDraftStore({
    repoId: cancelFailRepoId,
    indexVersion: cancelFailSnap.indexVersion,
    aiTransport: {
      generateCommitMessage: () => {
        notifyDispatched();
        return new Promise<void>(() => {});
      },
      cancelGeneration: async () => {
        throw {
          code: 'Internal',
          message: '后端取消通道暂时繁忙',
          retryable: true,
          details: null,
        };
      },
    },
  });
  let cancelFailedHtml = '';
  try {
    cancelFailedStore.startAiGeneration({
      repoId: cancelFailRepoId,
      indexVersion: cancelFailSnap.indexVersion,
    });
    await dispatchedPromise;
    await cancelFailedStore.stopAiGeneration('user_cancel');
    cancelFailedHtml = render(AiControls, {
      props: {
        store: cancelFailedStore,
        actions: null,
        snapshot: cancelFailSnap,
        aiConfigured: false,
        onOpenAiSettings: () => {},
      },
    }).body;
  } finally {
    cancelFailedStore.dispose();
  }

  // 2. 真实 error 终态（确保 .ai-error-banner 从真实模板提取）
  const errorRepoId = 'repo-ssr-ai-error';
  const errorSnap = makeFixtureSnapshot(errorRepoId);
  const errorStore = createDraftStore({
    repoId: errorRepoId,
    indexVersion: errorSnap.indexVersion,
  });
  let errorHtml = '';
  try {
    errorStore.beginAiStream({
      requestId: 'req-ssr-ai-error',
      operationId: 'op-ssr-ai-error',
      repoId: errorRepoId,
      indexVersion: errorSnap.indexVersion,
      draftRevision: errorStore.draftRevision,
    });
    errorStore.applyStreamFrame({
      kind: 'failed',
      requestId: 'req-ssr-ai-error',
      operationId: 'op-ssr-ai-error',
      seq: 1,
      error: {
        code: 'Internal',
        message: '模拟 AI 服务请求失败',
        retryable: true,
        details: null,
      },
    });
    errorHtml = render(AiControls, {
      props: {
        store: errorStore,
        actions: null,
        snapshot: errorSnap,
        aiConfigured: false,
        onOpenAiSettings: () => {},
      },
    }).body;
  } finally {
    errorStore.dispose();
  }

  return {
    cancelFailedWrappedHtml: wrapInSplitAndApp(cancelFailedHtml),
    errorWrappedHtml: wrapInSplitAndApp(errorHtml),
  };
}

/** 渲染真实 Toolbar 组合组件（启用 M11c 控件且处于空闲活动状态） */
function buildToolbarSsrHtml(): string {
  const repoId = 'repo-ssr-toolbar-layout';
  return render(Toolbar, {
    props: {
      snapshot: makeFixtureSnapshot(repoId),
      refs: makeFixtureRefTree(repoId),
      enableM11cControls: true,
      bindNativeMenu: false,
      platform: 'macos',
      isBusy: false,
    },
  }).body;
}

/** 渲染真实 SidebarDetachedHead 组件（含图标、徽章、7 位短哈希、脏标记与建分支按钮） */
function buildDetachedHeadSsrHtml(): string {
  const info = resolveSidebarDetachedHeadInfo({
    headKind: 'Detached',
    headOid: '37f69d51234567890abcdef1234567890abcdef1',
    canCreateBranchAtHead: true,
  });
  if (info === null) {
    throw new Error('构造分离头 SSR 夹具模型失败');
  }
  return render(SidebarDetachedHead, {
    props: {
      info,
      dirty: true,
      onBrowse: () => {},
      onCreateBranchAtHead: () => {},
    },
  }).body;
}

// 模块初始化阶段同步/顶层一次渲染真实生产 SSR 模板并构建只读静态 DOM 树（避免每次故障注入重复渲染）
const COMPOSER_SSR_HTML = buildComposerSsrHtml();
const AI_CONTROLS_SSR_PAIR = await buildAiControlsSsrHtmlPair();
const TOOLBAR_SSR_HTML = buildToolbarSsrHtml();
const DETACHED_HEAD_SSR_HTML = buildDetachedHeadSsrHtml();

function createComposerDomTree(): ComposerSsrDomTree {
  const htmlNode: StaticDomNode = { tag: 'html', children: [] };
  parseSsrHtmlToStaticDomTree(COMPOSER_SSR_HTML, {
    parent: htmlNode,
    defaultScope: 'WorkingCopySplit',
    scopeRules: COMPOSER_SCOPE_RULES,
  });
  return {
    htmlNode,
    splitSlotNode: requireStaticNode(
      findStaticNodeByTestId(htmlNode, 'working-copy-composer-slot'),
      '.working-copy-composer-slot',
    ),
    composerSlotNode: requireStaticNode(
      findStaticNodeByTestId(htmlNode, 'composer-slot'),
      '.composer-slot',
    ),
    rootNode: requireStaticNode(
      findStaticNodeByTestId(htmlNode, 'composer-root'),
      '.composer-root',
    ),
    formNode: requireStaticNode(
      findStaticNodeByClass(htmlNode, 'composer-form'),
      '.composer-form',
    ),
    scrollBodyNode: requireStaticNode(
      findStaticNodeByTestId(htmlNode, 'composer-scroll-body'),
      '.composer-scroll-body',
    ),
    draftSectionNode: requireStaticNode(
      findStaticNodeByTestId(htmlNode, 'composer-draft-section'),
      '.draft-section',
    ),
    bodyExpandedNode: requireStaticNode(
      findStaticNodeByClass(htmlNode, 'field-group-body-expanded'),
      '.field-group-body-expanded',
    ),
    actionDockNode: requireStaticNode(
      findStaticNodeByTestId(htmlNode, 'composer-action-dock'),
      '.composer-action-dock',
    ),
    commitBtnNode: requireStaticNode(
      findStaticNodeByTestId(htmlNode, 'composer-commit-button'),
      '.composer-btn-primary',
    ),
    auxPanelsNode: requireStaticNode(
      findStaticNodeByTestId(htmlNode, 'composer-aux-panels'),
      '.composer-aux-panels',
    ),
  };
}

function createAiControlsDomTree(): AiControlsSsrDomTree {
  const htmlNode: StaticDomNode = { tag: 'html', children: [] };
  parseSsrHtmlToStaticDomTree(AI_CONTROLS_SSR_PAIR.cancelFailedWrappedHtml, {
    parent: htmlNode,
    defaultScope: 'WorkingCopySplit',
    scopeRules: COMPOSER_SCOPE_RULES,
  });

  const errorHtmlNode: StaticDomNode = { tag: 'html', children: [] };
  parseSsrHtmlToStaticDomTree(AI_CONTROLS_SSR_PAIR.errorWrappedHtml, {
    parent: errorHtmlNode,
    defaultScope: 'WorkingCopySplit',
    scopeRules: COMPOSER_SCOPE_RULES,
  });

  return {
    htmlNode,
    composerSlotNode: requireStaticNode(
      findStaticNodeByTestId(htmlNode, 'composer-slot'),
      '.composer-slot',
    ),
    appSlotNode: requireStaticNode(
      findStaticNodeByClass(htmlNode, 'composer-ai-slot'),
      '.composer-ai-slot',
    ),
    aiRootNode: requireStaticNode(
      findStaticNodeByTestId(htmlNode, 'ai-controls-root'),
      '.ai-controls[data-cancel-phase="cancel_failed"]',
    ),
    retryRowNode: requireStaticNode(
      findStaticNodeByTestId(htmlNode, 'ai-controls-cancel-error'),
      '.ai-hint-row[data-testid="ai-controls-cancel-error"]',
    ),
    retryBtnNode: requireStaticNode(
      findStaticNodeByTestId(htmlNode, 'ai-controls-retry-cancel-button'),
      'button[data-testid="ai-controls-retry-cancel-button"]',
    ),
    errorBannerNode: requireStaticNode(
      findStaticNodeByTestId(errorHtmlNode, 'ai-controls-error'),
      '.ai-error-banner[data-testid="ai-controls-error"]',
    ),
  };
}

function createToolbarDomTree(): ToolbarSsrDomTree {
  const htmlNode: StaticDomNode = { tag: 'html', children: [] };
  parseSsrHtmlToStaticDomTree(TOOLBAR_SSR_HTML, {
    parent: htmlNode,
    defaultScope: 'Toolbar',
    scopeRules: TOOLBAR_SCOPE_RULES,
  });
  return {
    htmlNode,
    toolbarRootNode: requireStaticNode(
      findStaticNodeByTestId(htmlNode, 'toolbar-root'),
      '.turret-toolbar-root',
    ),
    repoSummaryNode: requireStaticNode(
      findStaticNodeByTestId(htmlNode, 'toolbar-repo-summary'),
      '.toolbar-repo-summary',
    ),
    actionGroupNode: requireStaticNode(
      findStaticNodeByClass(htmlNode, 'toolbar-action-group'),
      '.toolbar-action-group',
    ),
    collapsibleLabelNode: requireStaticNode(
      findStaticNodeByClass(htmlNode, 'toolbar-btn-label-collapsible'),
      '.toolbar-btn-label-collapsible',
    ),
    m11cControlsNode: requireStaticNode(
      findStaticNodeByTestId(htmlNode, 'toolbar-m11c-controls'),
      '.toolbar-m11c-controls',
    ),
    pullStrategyChipNode: requireStaticNode(
      findStaticNodeByTestId(htmlNode, 'sync-pull-strategy-badge'),
      '.sync-strategy-chip',
    ),
    activityAreaNode: requireStaticNode(
      findStaticNodeByClass(htmlNode, 'toolbar-activity-area'),
      '.toolbar-activity-area',
    ),
    activityToggleBtnNode: requireStaticNode(
      findStaticNodeByTestId(htmlNode, 'toolbar-activity-toggle'),
      '.activity-toggle-btn',
    ),
    activityIdleLabelNode: requireStaticNode(
      findStaticNodeByTestId(htmlNode, 'toolbar-activity-idle'),
      '.activity-idle-label',
    ),
  };
}

function createDetachedHeadDomTree(): DetachedHeadSsrDomTree {
  const htmlNode: StaticDomNode = { tag: 'html', children: [] };
  parseSsrHtmlToStaticDomTree(DETACHED_HEAD_SSR_HTML, {
    parent: htmlNode,
    defaultScope: 'SidebarDetachedHead',
  });
  return {
    htmlNode,
    hostNode: requireStaticNode(
      findStaticNodeByClass(htmlNode, 'detached-head-host'),
      '.detached-head-host',
    ),
    cardNode: requireStaticNode(
      findStaticNodeByTestId(htmlNode, 'sidebar-detached-head'),
      '.detached-head-card',
    ),
    triggerNode: requireStaticNode(
      findStaticNodeByTestId(htmlNode, 'sidebar-detached-head-trigger'),
      '.detached-head-trigger',
    ),
    iconNode: requireStaticNode(
      findStaticNodeByClass(htmlNode, 'detached-head-icon'),
      '.detached-head-icon',
    ),
    badgesNode: requireStaticNode(
      findStaticNodeByClass(htmlNode, 'detached-head-badges'),
      '.detached-head-badges',
    ),
    labelNode: requireStaticNode(
      findStaticNodeByTestId(htmlNode, 'sidebar-detached-head-label'),
      '.detached-head-label',
    ),
  };
}

const CACHED_COMPOSER_DOM = createComposerDomTree();
const CACHED_AI_CONTROLS_DOM = createAiControlsDomTree();
const CACHED_TOOLBAR_DOM = createToolbarDomTree();
const CACHED_DETACHED_HEAD_DOM = createDetachedHeadDomTree();

/** 获取与真实生产模板对齐的提交区静态 DOM 树 */
export function getComposerSsrDomTree(): ComposerSsrDomTree {
  return CACHED_COMPOSER_DOM;
}

/** 获取与真实生产模板对齐的 AI 控制区静态 DOM 树（含 cancel_failed 与 error 态） */
export function getAiControlsSsrDomTree(): AiControlsSsrDomTree {
  return CACHED_AI_CONTROLS_DOM;
}

/** 获取与真实生产模板对齐的主工具栏静态 DOM 树 */
export function getToolbarSsrDomTree(): ToolbarSsrDomTree {
  return CACHED_TOOLBAR_DOM;
}

/** 获取与真实生产模板对齐的侧栏分离头静态 DOM 树 */
export function getDetachedHeadSsrDomTree(): DetachedHeadSsrDomTree {
  return CACHED_DETACHED_HEAD_DOM;
}
