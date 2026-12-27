// 本轮纯前端修复针对性单元测试：
// - 目标 1（C-R1-P1-09）：工具栏动作去重、在途互斥、handoff、invocationToken 与 M11c 交接桥按仓库作用域隔离；
// - 目标 3（R2-P2-01）：区分当前未解决冲突、历史已恢复冲突与等待 Continue 的进行中操作，重扫失败时控制器摘要与工具栏计数一致；
// - 目标 3（R2-P2-02）：按真实 Rust branch_errors.rs 返回结构覆盖合并提交被拒（重扫成功/失败）与 Pull 零冲突兜底；
// - 目标 3（R2-P2-03）：Continue 再次冲突且重扫失败保留脱敏去重诊断且不误翻失败计数，失败路径共享日志提取；
// - 目标 3（R2-P2-04）：文件名含 Unresolved conflict / unmerged files 触发宽泛 reason: "conflict" 时纠正为覆盖保护。

import { render } from 'svelte/server';
import { afterEach, describe, expect, it } from 'vitest';
import type { ActionRuntimeContext } from '$lib/actions';
import {
  IPC_COMMANDS,
  setIpcTransportAdapter,
  type CommandError,
  type RefTreeSnapshot,
  type RepoSnapshot,
  type SyncOperationResponse,
} from '$lib/ipc';
import { createActionsStore } from '$stores/actions.svelte';
import { repoStore } from '$stores/repo.svelte';
import { createBranchMergeOperations } from '../../src/app/branch-merge-operations';
import { parseBranchWritePartialOutcome } from '../../src/app/branch-input';
import {
  classifyBranchCommandError,
  inferShellNoticeFromText,
  type ShellNoticeInput,
  type ShellNoticePayload,
} from '../../src/app/branch-operation-feedback';
import ShellNotices from '../../src/app/ShellNotices.svelte';
import { createShellViewState } from '../../src/app/shell-view-state.svelte';
import { createRepoOperationState } from '../../src/app/repo-operation-state.svelte';
import { createRepoWriteOperations } from '../../src/app/repo-write-operations';
import { buildToolbarActivitySummary } from '../../src/app/shell-capabilities';
import { createSyncOperations } from '../../src/app/sync-operations';
import {
  classifyRepoConflictError,
  classifySyncOperationOutcome,
  extractPrimaryCommandErrorDetails,
  formatProtectiveRejectionDisplayMessage,
  isDirtyWorktreeOverwriteError,
  matchesStrictGitConflictDiagnosticText,
} from '../../src/app/sync-outcome';
import Activity from '../../src/components/toolbar/Activity.svelte';
import { createActivityController } from '../../src/components/toolbar/Activity.controller';
import {
  isRecoverableConflictError,
  resolveActivityTaskConflictDisplayState,
  resolveErrorLogOutputs,
} from '../../src/components/toolbar/Activity.taskModel';
import { createToolbarController } from '../../src/components/toolbar/Toolbar.controller';
import { createToolbarExecutionGuard } from '../../src/components/toolbar/Toolbar.dedup';
import { createToolbarM11cSyncBridge } from '../../src/components/toolbar/Toolbar.m11cBridge';
import { TOOLBAR_ACTION_IDS } from '../../src/components/toolbar/Toolbar.types';
import ToolbarActivityToggle from '../../src/components/toolbar/ToolbarActivityToggle.svelte';
import {
  buildStatusBannerModel,
  classifyBannerErrorKind,
  getErrorGuidance,
} from '../../src/components/working-copy/statusBannerModel';

interface Deferred<T> {
  promise: Promise<T>;
  resolve: (value: T) => void;
  reject: (reason?: unknown) => void;
}

function createDeferred<T>(): Deferred<T> {
  let resolve!: (value: T) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

function makeSnapshot(overrides: Partial<RepoSnapshot> = {}): RepoSnapshot {
  return {
    repoId: 'repo-step3-unit',
    worktreePath: '/tmp/turret-step3-unit',
    gitDirPath: '/tmp/turret-step3-unit/.git',
    stateVersion: 1,
    indexVersion: 1,
    headKind: 'Normal',
    headBranch: 'main',
    headOid: '1111111111111111111111111111111111111111',
    operationKind: 'None',
    operationStep: null,
    operationTotal: null,
    conflictCount: 0,
    conflictedPaths: [],
    files: [],
    allowedActions: {
      hasStagedChanges: false,
      canCommit: false,
      canStage: false,
      canUnstage: false,
      canContinueOperation: false,
      canSkipOperation: false,
      canAbortOperation: false,
      canCreateBranchAtHead: true,
    },
    ...overrides,
  };
}

function makeRefs(repoId: string, headOid: string, stateVersion = 1): RefTreeSnapshot {
  return {
    repoId,
    stateVersion,
    headRef: 'refs/heads/main',
    headOid,
    dirty: false,
    lastFetchTimestampMs: null,
    localBranches: [
      {
        fullName: 'refs/heads/main',
        shortName: 'main',
        kind: 'LocalBranch',
        targetOid: headOid,
        isHead: true,
        upstreamFullName: 'refs/remotes/origin/main',
        aheadBehind: { ahead: 0, behind: 0, diverged: false },
        remoteName: 'origin',
      },
    ],
    remoteBranches: [],
    tags: [],
  };
}

function makeContext(overrides: Partial<ActionRuntimeContext> = {}): ActionRuntimeContext {
  return {
    focusScope: 'working_copy',
    isTextInputFocused: false,
    hasRepo: true,
    hasSelection: false,
    hasStagedChanges: false,
    hasUnstagedChanges: false,
    hasActiveOperation: false,
    hasUpstream: true,
    isBusy: false,
    ...overrides,
  };
}

function makeKeyEvent(init: {
  key: string;
  code: string;
  metaKey?: boolean;
  ctrlKey?: boolean;
  altKey?: boolean;
  shiftKey?: boolean;
}) {
  let prevented = false;
  return {
    event: {
      key: init.key,
      code: init.code,
      metaKey: init.metaKey === true,
      ctrlKey: init.ctrlKey === true,
      altKey: init.altKey === true,
      shiftKey: init.shiftKey === true,
      repeat: false,
      defaultPrevented: false,
      preventDefault() {
        prevented = true;
      },
    },
    get prevented() {
      return prevented;
    },
  };
}

afterEach(() => {
  setIpcTransportAdapter(null);
  repoStore.reset();
});

describe('目标 1（C-R1-P1-09）：切仓同快捷键与工具栏去重按仓库作用域隔离', () => {
  it('仓 A 在途 Fetch/Pull/Push 时切到仓 B 触发同快捷键或按钮不被拦截，切回仓 A 仍防重，全局动作保持全局防重', async () => {
    let clock = 1000;
    let activeRepoId: string | null = 'repo-a';
    let generation = 1;

    const pendingByKey = new Map<string, Deferred<void>>();
    const startedLog: string[] = [];

    const actions = createActionsStore({
      deliveredWaves: ['10P', '10E.3', '11B.1', '11C.3'],
    });

    const controller = createToolbarController({
      actions,
      now: () => clock,
      dedupWindowMs: 80,
      platform: 'macos',
      deliveredWaves: ['10P', '10E.3', '11B.1', '11C.3'],
      getActiveRepoId: () => activeRepoId,
      getSelectionEpoch: () => generation,
      getContext: () => makeContext({ hasRepo: activeRepoId !== null }),
      onFetchRepo: () => {
        const key = `fetch:${activeRepoId}`;
        startedLog.push(key);
        const d = createDeferred<void>();
        pendingByKey.set(key, d);
        return d.promise;
      },
      onPullRepo: () => {
        const key = `pull:${activeRepoId}`;
        startedLog.push(key);
        const d = createDeferred<void>();
        pendingByKey.set(key, d);
        return d.promise;
      },
      onPushRepo: () => {
        const key = `push:${activeRepoId}`;
        startedLog.push(key);
        const d = createDeferred<void>();
        pendingByKey.set(key, d);
        return d.promise;
      },
      onOpenQuickly: () => {
        const key = 'open_quickly:global';
        startedLog.push(key);
        const d = createDeferred<void>();
        pendingByKey.set(key, d);
        return d.promise;
      },
    });

    // 1. 仓 A 按 Cmd+Alt+F 发起挂起 Fetch
    const keyFetchA = makeKeyEvent({ key: 'f', code: 'KeyF', metaKey: true, altKey: true });
    const fetchAPromise = controller.handleKeyDown(keyFetchA.event);
    await Promise.resolve();

    expect(startedLog).toEqual(['fetch:repo-a']);
    expect(controller.isActionInFlight(TOOLBAR_ACTION_IDS.FETCH)).toBe(true);
    expect(controller.getState().inFlightActionIds).toContain(TOOLBAR_ACTION_IDS.FETCH);

    // 2. 同仓 A 再次按 Cmd+Alt+F 被严格拦截为 in_flight
    const dupFetchA = await controller.handleKeyDown(
      makeKeyEvent({ key: 'f', code: 'KeyF', metaKey: true, altKey: true }).event,
    );
    expect(dupFetchA?.executed).toBe(false);
    expect(dupFetchA?.deduplicated).toBe(true);
    expect(dupFetchA?.reason).toBe('in_flight');

    // 3. 仅推进 5ms（远小于 80ms 短防重窗）即切到仓 B：仓 B 不误显仓 A 在途态
    clock += 5;
    activeRepoId = 'repo-b';
    generation += 1;

    expect(controller.isActionInFlight(TOOLBAR_ACTION_IDS.FETCH)).toBe(false);
    expect(controller.isActionInFlight(TOOLBAR_ACTION_IDS.FETCH, 'repo-a')).toBe(true);
    expect(controller.getState().inFlightActionIds).not.toContain(TOOLBAR_ACTION_IDS.FETCH);
    const repoBDesc = controller
      .getButtonDescriptors({ platform: 'macos' })
      .find((d) => d.actionId === TOOLBAR_ACTION_IDS.FETCH);
    expect(repoBDesc?.inFlight).toBe(false);
    expect(repoBDesc?.enabled).toBe(true);

    // 4. 在仓 B 按同一快捷键 Cmd+Alt+F：不被仓 A 的在途锁或 80ms 短窗拦截，立即执行仓 B Fetch
    const keyFetchB = makeKeyEvent({ key: 'f', code: 'KeyF', metaKey: true, altKey: true });
    const fetchBPromise = controller.handleKeyDown(keyFetchB.event);
    await Promise.resolve();

    expect(startedLog).toEqual(['fetch:repo-a', 'fetch:repo-b']);
    expect(controller.isActionInFlight(TOOLBAR_ACTION_IDS.FETCH)).toBe(true);
    expect(controller.getState().inFlightActionIds).toContain(TOOLBAR_ACTION_IDS.FETCH);

    // 仓 B 同动作在途再按快捷键仍严格防重
    const dupFetchB = await controller.handleKeyDown(
      makeKeyEvent({ key: 'f', code: 'KeyF', metaKey: true, altKey: true }).event,
    );
    expect(dupFetchB?.executed).toBe(false);
    expect(dupFetchB?.reason).toBe('in_flight');

    // 5. 切回仓 A（仓 A 仍在途）：仓 A 依然反映在途并防重
    activeRepoId = 'repo-a';
    generation += 1;
    expect(controller.isActionInFlight(TOOLBAR_ACTION_IDS.FETCH)).toBe(true);
    const dupBackToA = await controller.triggerFromButton(TOOLBAR_ACTION_IDS.FETCH);
    expect(dupBackToA.executed).toBe(false);
    expect(dupBackToA.reason).toBe('in_flight');

    // 6. 仓 A 完成仅释放仓 A，仓 B 仍保持在途
    pendingByKey.get('fetch:repo-a')!.resolve();
    const fetchAResult = await fetchAPromise;
    expect(fetchAResult?.executed).toBe(true);
    expect(controller.isActionInFlight(TOOLBAR_ACTION_IDS.FETCH, 'repo-a')).toBe(false);
    expect(controller.isActionInFlight(TOOLBAR_ACTION_IDS.FETCH, 'repo-b')).toBe(true);

    // 仓 A 完成后仍在 80ms 防重窗内，同仓 A 再次触发仍防重
    clock += 10;
    const shortWindowDupA = await controller.triggerFromButton(TOOLBAR_ACTION_IDS.FETCH);
    expect(shortWindowDupA.executed).toBe(false);
    expect(shortWindowDupA.deduplicated).toBe(true);
    expect(shortWindowDupA.reason).toBe('deduplicated');

    // 结束仓 B
    pendingByKey.get('fetch:repo-b')!.resolve();
    const fetchBResult = await fetchBPromise;
    expect(fetchBResult?.executed).toBe(true);
    expect(controller.isActionInFlight(TOOLBAR_ACTION_IDS.FETCH, 'repo-b')).toBe(false);

    // 7. 同样验证 Pull（Cmd+Shift+L）与 Push（Cmd+Shift+P）跨仓独立并发
    clock += 200;
    activeRepoId = 'repo-a';
    const pullAPromise = controller.handleKeyDown(
      makeKeyEvent({ key: 'l', code: 'KeyL', metaKey: true, shiftKey: true }).event,
    );
    const pushAPromise = controller.handleKeyDown(
      makeKeyEvent({ key: 'p', code: 'KeyP', metaKey: true, shiftKey: true }).event,
    );
    await Promise.resolve();

    activeRepoId = 'repo-b';
    const pullBPromise = controller.handleKeyDown(
      makeKeyEvent({ key: 'l', code: 'KeyL', metaKey: true, shiftKey: true }).event,
    );
    const pushBPromise = controller.handleKeyDown(
      makeKeyEvent({ key: 'p', code: 'KeyP', metaKey: true, shiftKey: true }).event,
    );
    await Promise.resolve();

    expect(startedLog).toContain('pull:repo-a');
    expect(startedLog).toContain('pull:repo-b');
    expect(startedLog).toContain('push:repo-a');
    expect(startedLog).toContain('push:repo-b');

    pendingByKey.get('pull:repo-a')!.resolve();
    pendingByKey.get('pull:repo-b')!.resolve();
    pendingByKey.get('push:repo-a')!.resolve();
    pendingByKey.get('push:repo-b')!.resolve();
    expect((await pullAPromise)?.executed).toBe(true);
    expect((await pullBPromise)?.executed).toBe(true);
    expect((await pushAPromise)?.executed).toBe(true);
    expect((await pushBPromise)?.executed).toBe(true);

    // 8. 全局动作（repo.open_quickly，无 repo 依赖）切仓或无仓库时仍保持全局防重与在途态
    clock += 200;
    activeRepoId = 'repo-a';
    const oqPromise = controller.triggerFromButton(TOOLBAR_ACTION_IDS.OPEN_QUICKLY);
    await Promise.resolve();
    expect(controller.isActionInFlight(TOOLBAR_ACTION_IDS.OPEN_QUICKLY)).toBe(true);

    activeRepoId = 'repo-b';
    expect(controller.isActionInFlight(TOOLBAR_ACTION_IDS.OPEN_QUICKLY)).toBe(true);
    const oqBlockedInB = await controller.triggerFromButton(TOOLBAR_ACTION_IDS.OPEN_QUICKLY);
    expect(oqBlockedInB.executed).toBe(false);
    expect(oqBlockedInB.reason).toBe('in_flight');

    activeRepoId = null;
    expect(controller.getState().inFlightActionIds).toContain(TOOLBAR_ACTION_IDS.OPEN_QUICKLY);
    pendingByKey.get('open_quickly:global')!.resolve();
    expect((await oqPromise).executed).toBe(true);

    controller.dispose();
  });

  it('ToolbarExecutionGuard 与 ToolbarM11cSyncBridge 向后兼容无参调用并隔离跨仓并发返回值与 invocationToken', async () => {
    // 1. 守卫无参签名向后兼容 + 按仓隔离 invocationToken
    const guard = createToolbarExecutionGuard({ dedupWindowMs: 80 });
    const legacyToken = guard.buildInvocationToken('repo.refresh', { invocationId: 'same-id' });
    expect(legacyToken).toBe('inv:repo.refresh:same-id');

    const tokenA = guard.buildInvocationToken('remote.fetch', { invocationId: 'same-id' }, 'repo-a');
    const tokenB = guard.buildInvocationToken('remote.fetch', { invocationId: 'same-id' }, 'repo-b');
    expect(tokenA).not.toBe(tokenB);
    guard.markStarted('remote.fetch', tokenA, 100, 'keyboard', 'repo-a');
    expect(guard.isDuplicate('remote.fetch', tokenA, 110, 'repo-a')).toBe('in_flight');
    expect(guard.isDuplicate('remote.fetch', tokenB, 110, 'repo-b')).toBeNull();
    guard.markFinished('remote.fetch', 'repo-a');
    expect(guard.isDuplicate('remote.fetch', tokenA, 500, 'repo-a')).toBe('deduplicated');
    expect(guard.isDuplicate('remote.fetch', tokenB, 500, 'repo-b')).toBeNull();

    // 2. M11c 交接桥跨仓并发按钮 Fetch：两仓返回值各自精确返回，绝不互相覆写或清零
    let activeRepoId = 'repo-a';
    const snapA = makeSnapshot({ repoId: 'repo-a', stateVersion: 2 });
    const snapB = makeSnapshot({ repoId: 'repo-b', stateVersion: 5 });
    const deferA = createDeferred<SyncOperationResponse>();
    const deferB = createDeferred<SyncOperationResponse>();

    const bridge = createToolbarM11cSyncBridge();
    const ctrl = createToolbarController({
      actions: createActionsStore({ deliveredWaves: ['10P', '10E.3', '11C.3'] }),
      deliveredWaves: ['10P', '10E.3', '11C.3'],
      dedupWindowMs: 0,
      getActiveRepoId: () => activeRepoId,
      getContext: () => makeContext({ hasRepo: true }),
    });
    const unreg = bridge.registerOwnedHandlers({
      target: ctrl,
      getSnapshot: () => (activeRepoId === 'repo-a' ? snapA : snapB),
      getPullStrategy: () => 'merge',
      syncFetchHandler: (payload) =>
        payload.repoId === 'repo-a' ? deferA.promise : deferB.promise,
    });

    const pA = bridge.triggerSyncFetch({
      payload: {
        repoId: 'repo-a',
        remoteName: null,
        prune: false,
        authMode: 'foregroundInteractive',
        expectedStateVersion: 2,
      },
      hasExternalController: false,
      activeController: ctrl,
      runtimeContext: makeContext({ hasRepo: true }),
      platform: 'macos',
    });

    activeRepoId = 'repo-b';
    const pB = bridge.triggerSyncFetch({
      payload: {
        repoId: 'repo-b',
        remoteName: null,
        prune: false,
        authMode: 'foregroundInteractive',
        expectedStateVersion: 5,
      },
      hasExternalController: false,
      activeController: ctrl,
      runtimeContext: makeContext({ hasRepo: true }),
      platform: 'macos',
    });

    const respA: SyncOperationResponse = {
      operationId: 'op-a',
      snapshot: snapA,
      refs: makeRefs('repo-a', snapA.headOid!, 2),
      rejectedNonFastForward: false,
      hasConflicts: false,
      diagnosticOutput: 'from-a',
    };
    const respB: SyncOperationResponse = {
      operationId: 'op-b',
      snapshot: snapB,
      refs: makeRefs('repo-b', snapB.headOid!, 5),
      rejectedNonFastForward: false,
      hasConflicts: false,
      diagnosticOutput: 'from-b',
    };

    // 故意反序完成：B 先返回、A 后返回，验证两者返回值均精准无串扰
    deferB.resolve(respB);
    expect(await pB).toEqual(respB);
    deferA.resolve(respA);
    expect(await pA).toEqual(respA);

    unreg();
    ctrl.dispose();
  });
});

describe('目标 3（R2-P2-01）：历史已恢复冲突、等待 Continue 与重扫失败快照新鲜度一致化', () => {
  it('冲突恢复后再触发无冲突干净 Rebasing 不再误计冲突为 1，重选历史冲突记录不再误显「冲突待解决」', () => {
    const repoId = 'repo-r2p201';
    const cleanV1 = makeSnapshot({ repoId, stateVersion: 1, operationKind: 'None', conflictCount: 0 });
    const conflictV2 = makeSnapshot({
      repoId,
      stateVersion: 2,
      operationKind: 'Merging',
      conflictCount: 1,
      conflictedPaths: ['shared.txt'],
    });
    const resolvedCleanV3 = makeSnapshot({
      repoId,
      stateVersion: 3,
      operationKind: 'None',
      conflictCount: 0,
      conflictedPaths: [],
    });
    const cleanRebasingV4 = makeSnapshot({
      repoId,
      stateVersion: 4,
      operationKind: 'Rebasing',
      operationStep: 1,
      operationTotal: 2,
      conflictCount: 0,
      conflictedPaths: [],
      allowedActions: {
        hasStagedChanges: true,
        canCommit: false,
        canStage: false,
        canUnstage: true,
        canContinueOperation: true,
        canSkipOperation: true,
        canAbortOperation: true,
        canCreateBranchAtHead: true,
      },
    });

    const activity = createActivityController({ activeRepoId: repoId });
    activity.syncRepoSnapshot?.(cleanV1, { setActive: true });

    // 1. 历史 Merge 触发真实冲突
    const conflictTask = activity.startTask({
      operationId: 'op-merge-hist',
      repoId,
      title: 'Merge feature/old-conflict',
      operationType: 'branch_merge',
    });
    activity.syncRepoSnapshot?.(conflictV2, { setActive: true });
    activity.markConflict(conflictTask.taskId, {
      code: 'RepoConflict',
      message: 'CONFLICT (content): Merge conflict in shared.txt',
      retryable: false,
      details: {
        reason: 'merge_conflict',
        conflictCount: 1,
        conflictedPaths: ['shared.txt'],
        diagnostic: 'CONFLICT (content): Merge conflict in shared.txt',
      },
    });
    expect(activity.getSummary().conflictCount).toBe(1);
    expect(
      resolveActivityTaskConflictDisplayState(
        activity.getTask(conflictTask.taskId)!,
        activity.getState().tasks,
        {
          activeRepoId: repoId,
          activeSnapshot: conflictV2,
          repoConflictTracking: activity.getState().repoConflictTracking,
        },
      ),
    ).toBe('active_conflict');

    // 2. Abort 恢复干净
    const abortTask = activity.startTask({
      operationId: 'op-abort-hist',
      repoId,
      title: 'Abort Operation (Merging)',
      operationType: 'operation_exit',
    });
    activity.syncRepoSnapshot?.(resolvedCleanV3, { setActive: true });
    activity.completeTask(abortTask.taskId, { message: '已中止合并' });
    expect(activity.getSummary().conflictCount).toBe(0);
    expect(activity.getSummary().pendingContinueCount).toBe(0);

    // 3. 恢复后触发另一次干净无冲突的 Rebasing：绝不得将 conflictCount 重新误计为 1
    activity.syncRepoSnapshot?.(cleanRebasingV4, { setActive: true });
    const summaryAfterCleanRebase = activity.getSummary();
    expect(summaryAfterCleanRebase.conflictCount).toBe(0);
    expect(summaryAfterCleanRebase.hasConflict).toBe(false);
    expect(summaryAfterCleanRebase.pendingContinueCount).toBe(1);
    expect(summaryAfterCleanRebase.hasPendingContinue).toBe(true);

    const toolbarSummary = buildToolbarActivitySummary(activity.getState(), {
      activeRepoId: repoId,
      activeSnapshot: cleanRebasingV4,
    });
    expect(toolbarSummary.conflictCount).toBe(0);
    expect(toolbarSummary.hasConflict).toBe(false);
    expect(toolbarSummary.pendingContinueCount).toBe(1);

    const toggleHtml = render(ToolbarActivityToggle, {
      props: {
        activityOpen: false,
        activityControlsId: 'turret-activity-panel',
        effectiveActivity: toolbarSummary,
        onToggle: () => {},
      },
    }).body;
    expect(toggleHtml).not.toContain('toolbar-activity-conflict-badge');
    expect(toggleHtml).toContain('toolbar-activity-pending-continue-badge');

    // 4. 重新选中历史已恢复冲突任务：列表、详情状态胶囊与摘要横幅不再显示「冲突待解决」，原记录与诊断日志仍完整保留
    activity.selectTask(conflictTask.taskId);
    const historyPanelHtml = render(Activity, {
      props: {
        controller: activity,
        open: true,
        selectedTaskId: conflictTask.taskId,
        activeRepoId: repoId,
        activeSnapshot: cleanRebasingV4,
      },
    }).body;
    expect(historyPanelHtml).toContain('data-conflict-count="0"');
    expect(historyPanelHtml).toContain('data-pending-continue-count="1"');
    expect(historyPanelHtml).toContain('data-conflict-lifecycle="resolved_history"');
    expect(historyPanelHtml).toContain('已恢复冲突');
    expect(historyPanelHtml).toContain('[历史冲突·已恢复]');
    expect(historyPanelHtml).toContain('CONFLICT (content): Merge conflict in shared.txt');
    expect(historyPanelHtml).not.toContain('冲突待解决');
    expect(historyPanelHtml).not.toContain('[冲突待解决]');

    activity.dispose();
  });

  it('真实冲突后写后重扫失败导致外部快照滞留旧干净版本时，控制器摘要、工具栏计数与 Activity 抽屉保持一致（均为 1），补扫新快照后同步归零', () => {
    const repoId = 'repo-r2p201-stale-rescan';
    const staleCleanV1 = makeSnapshot({
      repoId,
      stateVersion: 1,
      indexVersion: 1,
      operationKind: 'None',
      conflictCount: 0,
      conflictedPaths: [],
    });
    const freshCleanV2 = makeSnapshot({
      repoId,
      stateVersion: 2,
      indexVersion: 2,
      operationKind: 'None',
      conflictCount: 0,
      conflictedPaths: [],
    });

    const activity = createActivityController({ activeRepoId: repoId });
    activity.syncRepoSnapshot?.(staleCleanV1, { setActive: true });

    const task = activity.startTask({
      operationId: 'op-conflict-rescan-fail',
      repoId,
      title: 'Merge feature/fail-rescan',
      operationType: 'branch_merge',
    });
    // 模拟真实冲突发生但写后重扫失败，外部 repoStore.snapshot 仍停留在旧的 staleCleanV1
    activity.markConflict(task.taskId, {
      code: 'RepoConflict',
      message: 'git merge 进入冲突状态：CONFLICT (content): Merge conflict in app.ts',
      retryable: false,
      details: {
        reason: 'merge_conflict',
        conflictCount: 1,
        conflictedPaths: ['app.ts'],
        diagnostic: 'CONFLICT (content): Merge conflict in app.ts',
      },
    });

    // 即使外部再次同步滞留的旧版本干净快照，也不得误清冲突待决态
    activity.syncRepoSnapshot?.(staleCleanV1, { setActive: true });

    const ctrlSummary = activity.getSummary();
    const toolbarSummary = buildToolbarActivitySummary(activity.getState(), {
      activeRepoId: repoId,
      activeSnapshot: staleCleanV1,
    });
    expect(ctrlSummary.conflictCount).toBe(1);
    expect(toolbarSummary.conflictCount).toBe(1);
    expect(toolbarSummary.hasConflict).toBe(true);

    const panelHtml = render(Activity, {
      props: {
        controller: activity,
        open: true,
        activeRepoId: repoId,
        activeSnapshot: staleCleanV1,
      },
    }).body;
    expect(panelHtml).toContain('data-conflict-count="1"');
    expect(panelHtml).toContain('冲突待解决 1');

    // 后续补偿刷新拿到真正更新版本（stateVersion: 2 > 1）的干净快照，三端同步归零
    activity.syncRepoSnapshot?.(freshCleanV2, { setActive: true });
    expect(activity.getSummary().conflictCount).toBe(0);
    expect(
      buildToolbarActivitySummary(activity.getState(), {
        activeRepoId: repoId,
        activeSnapshot: freshCleanV2,
      }).conflictCount,
    ).toBe(0);

    activity.dispose();
  });
});

describe('目标 3（R2-P2-02）：真实 Rust 后端零冲突 merge_conflict 结构与 Pull 零冲突兜底不误判冲突', () => {
  it('按真实 Rust branch_errors.rs 返回结构（reason=merge_conflict, operationKind=Merging, conflictCount=0, conflictedPaths=[]）覆盖重扫成功与重扫失败', async () => {
    const repoId = 'repo-r2p202-real-rust';
    const oid = '5555555555555555555555555555555555555555';
    const cleanSnap = makeSnapshot({ repoId, stateVersion: 1, headOid: oid });
    const mergingZeroSnap = makeSnapshot({
      repoId,
      stateVersion: 2,
      headOid: oid,
      operationKind: 'Merging',
      conflictCount: 0,
      conflictedPaths: [],
      files: [],
    });

    // 与 src-tauri/src/git/cli_writer/branch_errors.rs:78-101 逐字段一致的真实后端错误结构
    const realRustMergingZeroRejectedErr: CommandError = {
      code: 'RepoConflict',
      message: 'git merge 进入冲突状态：fatal: cannot conclude merge (commit rejected by policy)',
      retryable: false,
      details: {
        reason: 'merge_conflict',
        operationKind: 'Merging',
        conflictCount: 0,
        conflictedPaths: [],
        diagnostic: 'fatal: cannot conclude merge (commit rejected by policy)',
      },
    };

    // 纯分类（有无快照均不误判为可恢复冲突）
    expect(classifyRepoConflictError(realRustMergingZeroRejectedErr, mergingZeroSnap)).toBe(
      'other_failure',
    );
    expect(classifyRepoConflictError(realRustMergingZeroRejectedErr, null)).toBe(
      'other_failure',
    );
    expect(isRecoverableConflictError(realRustMergingZeroRejectedErr, mergingZeroSnap)).toBe(
      false,
    );
    expect(isRecoverableConflictError(realRustMergingZeroRejectedErr, null)).toBe(false);

    // 卡片模型与顶部通知均不提示「未解决冲突」
    expect(classifyBannerErrorKind(realRustMergingZeroRejectedErr, mergingZeroSnap)).toBe(
      'error',
    );
    expect(classifyBannerErrorKind(realRustMergingZeroRejectedErr, null)).toBe('error');
    expect(getErrorGuidance(realRustMergingZeroRejectedErr, mergingZeroSnap)).not.toContain(
      '未解决冲突',
    );
    const noticeWithSnap = classifyBranchCommandError(
      'merge',
      realRustMergingZeroRejectedErr,
      '合并分支 feature/x',
      mergingZeroSnap,
    );
    expect(noticeWithSnap.category).toBe('rejected');
    expect(noticeWithSnap.title).not.toContain('未解决冲突');

    const noticeWithoutSnap = classifyBranchCommandError(
      'merge',
      realRustMergingZeroRejectedErr,
      '合并分支 feature/x',
      null,
    );
    expect(noticeWithoutSnap.category).toBe('rejected');
    expect(noticeWithoutSnap.title).not.toContain('未解决冲突');

    // 生产操作层端到端验证：分别测试重扫成功（Merging 零冲突）与重扫失败（null）
    for (const rescanOutcome of ['merging_zero', 'fail'] as const) {
      repoStore.reset();
      const gen = repoStore.selectRepo(repoId);
      repoStore.applySnapshot(cleanSnap, { generation: gen });

      setIpcTransportAdapter({
        async invoke<T>(command: string): Promise<T> {
          if (command === IPC_COMMANDS.REPO_MERGE_BRANCH) {
            throw realRustMergingZeroRejectedErr;
          }
          throw new Error(`未预期的 IPC 命令：${command}`);
        },
      });

      const activity = createActivityController({ activeRepoId: repoId });
      activity.syncRepoSnapshot?.(cleanSnap, { setActive: true });
      const opState = createRepoOperationState();
      let capturedNotice: ShellNoticePayload | null = null;
      let switchedToWorkingCopy = false;

      const mergeOps = createBranchMergeOperations({
        activityController: activity,
        sanitizeToolbarError: (e) => e,
        invokeCancelBackendOperation: async () => {},
        isSameActiveRepoSession: (id, g) =>
          repoStore.activeRepoId === id && repoStore.selectionGeneration === g,
        isAnyOperationBusy: () => false,
        repoOperationState: opState,
        setNotice: () => {},
        setStructuredNotice: (n) => {
          capturedNotice = n;
        },
        getHistoryRefName: () => null,
        setHistoryRefName: () => {},
        clearSelectedCommitOid: () => {},
        applyTransactionalRepoAndRefs: ({ snapshot, capturedGen }) => ({
          snapshotApplied: repoStore.applySnapshot(snapshot, { generation: capturedGen }),
          refsApplied: true,
        }),
        loadRefsForActiveRepo: async () => null,
        rescanRepoSnapshot: async () => {
          if (rescanOutcome === 'fail') {
            throw new Error('写后状态重扫 IO 异常');
          }
          repoStore.applySnapshot(mergingZeroSnap, { generation: gen });
          return mergingZeroSnap;
        },
        switchToWorkingCopyView: () => {
          switchedToWorkingCopy = true;
        },
        closeAllBranchDialogs: () => {},
        clearBranchDefaultStartPoint: () => {},
      });

      await expect(
        mergeOps.executeMergeOrRebaseBranch({
          mode: 'merge',
          refArg: 'refs/heads/feature/x',
          displayRef: 'feature/x',
        }),
      ).rejects.toMatchObject({ code: 'RepoConflict' });

      // 绝不进入冲突接管
      expect(switchedToWorkingCopy).toBe(false);
      expect(activity.getState().tasks[0]?.status).toBe('failed');
      expect(activity.getSummary().conflictCount).toBe(0);
      expect(activity.getSummary().failedCount).toBe(1);

      const bannerCard = buildStatusBannerModel(repoStore.snapshot, repoStore.lastError).error!;
      expect(bannerCard.kind).toBe('error');
      expect(bannerCard.guidance).not.toContain('未解决冲突');

      expect(capturedNotice).not.toBeNull();
      expect(capturedNotice!.category).toBe('rejected');
      expect(capturedNotice!.title).not.toContain('未解决冲突');

      activity.dispose();
    }
  });

  it('Pull 路径在权威快照零冲突且无真实 Git 冲突诊断时（含 hasConflicts=true 与 Merging 零冲突兜底）不误判为冲突', () => {
    const repoId = 'repo-r2p202-pull';
    const oid = '6666666666666666666666666666666666666666';
    const mergingZeroSnap = makeSnapshot({
      repoId,
      stateVersion: 4,
      headOid: oid,
      operationKind: 'Merging',
      conflictCount: 0,
      conflictedPaths: [],
    });
    const refs = makeRefs(repoId, oid, 4);

    // 1. Pull 返回 Merging 零冲突 + hasConflicts=true + 合并提交被拒诊断 -> 归为 failed，绝不归为 conflict
    const pullRejectedNoConflict = classifySyncOperationOutcome({
      kind: 'pull',
      title: 'Git Pull (Merge)',
      response: {
        operationId: 'op-pull-nff-zero',
        snapshot: mergingZeroSnap,
        refs,
        rejectedNonFastForward: false,
        hasConflicts: true,
        diagnosticOutput: 'fatal: cannot conclude merge (hook rejected)',
        refreshFailed: false,
      },
      safeRefreshError: null,
    });
    expect(pullRejectedNoConflict.businessOutcome).toBe('failed');
    expect(pullRejectedNoConflict.markActivityAsFailed).toBe(true);
    expect(pullRejectedNoConflict.noticeText).toContain('无未解决冲突文件');

    // 2. Pull 返回 Merging 零冲突 + hasConflicts=false + 无错误输出 -> 归为 operation_pending（待继续），绝不误判为冲突
    const pullPendingNoConflict = classifySyncOperationOutcome({
      kind: 'pull',
      title: 'Git Pull (Merge)',
      response: {
        operationId: 'op-pull-pending-zero',
        snapshot: mergingZeroSnap,
        refs,
        rejectedNonFastForward: false,
        hasConflicts: false,
        diagnosticOutput: '',
        refreshFailed: false,
      },
      safeRefreshError: null,
    });
    expect(pullPendingNoConflict.businessOutcome).toBe('operation_pending');
    expect(pullPendingNoConflict.markActivityAsFailed).toBe(false);

    // 3. 正向对照：真实 Pull 冲突（snapshot 含未解决冲突文件）仍严格判为 conflict
    const realConflictSnap = makeSnapshot({
      repoId,
      stateVersion: 5,
      headOid: oid,
      operationKind: 'Merging',
      conflictCount: 1,
      conflictedPaths: ['a.ts'],
    });
    const realPullConflict = classifySyncOperationOutcome({
      kind: 'pull',
      title: 'Git Pull (Merge)',
      response: {
        operationId: 'op-pull-real-conflict',
        snapshot: realConflictSnap,
        refs: makeRefs(repoId, oid, 5),
        rejectedNonFastForward: false,
        hasConflicts: true,
        diagnosticOutput: 'CONFLICT (content): Merge conflict in a.ts',
        refreshFailed: false,
      },
      safeRefreshError: null,
    });
    expect(realPullConflict.businessOutcome).toBe('conflict');
  });
});

describe('目标 3（R2-P2-03）：Continue 再次冲突且重扫失败时保留诊断、不翻回失败计数并共享失败日志提取', () => {
  it('Continue 再次冲突且重扫失败时基于明确 Git 冲突证据裁决为 conflict，终端日志不为空，控制器与工具栏计数一致为 1', async () => {
    const repoId = 'repo-r2p203-rescan-fail';
    const readyStep1 = makeSnapshot({
      repoId,
      stateVersion: 8,
      indexVersion: 4,
      operationKind: 'Rebasing',
      operationStep: 1,
      operationTotal: 2,
      conflictCount: 0,
      conflictedPaths: [],
      allowedActions: {
        hasStagedChanges: true,
        canCommit: false,
        canStage: false,
        canUnstage: true,
        canContinueOperation: true,
        canSkipOperation: true,
        canAbortOperation: true,
        canCreateBranchAtHead: true,
      },
    });
    const gen = repoStore.selectRepo(repoId);
    repoStore.applySnapshot(readyStep1, { generation: gen });

    const realContinueConflictErr: CommandError = {
      code: 'RepoConflict',
      message:
        'git rebase --continue: Auto-merging step2.ts\nCONFLICT (content): Merge conflict in step2.ts\nerror: could not apply 9a8b7c6... second step',
      retryable: false,
      details: null,
    };

    setIpcTransportAdapter({
      async invoke<T>(command: string): Promise<T> {
        if (command === IPC_COMMANDS.ACTION_DISPATCH) {
          throw realContinueConflictErr;
        }
        throw new Error(`未预期的 IPC 命令：${command}`);
      },
    });

    const activity = createActivityController({ activeRepoId: repoId });
    activity.syncRepoSnapshot?.(readyStep1, { setActive: true });
    const opState = createRepoOperationState();
    let lastNotice: unknown = null;

    const writeOps = createRepoWriteOperations({
      activityController: activity,
      repoOperationState: opState,
      invokeCancelBackendOperation: async () => {},
      isSameActiveRepoSession: (id, g) =>
        repoStore.activeRepoId === id && repoStore.selectionGeneration === g,
      rescanRepoSnapshot: async () => {
        throw new Error('写后状态重扫因瞬时锁失败');
      },
      syncStoresAfterSnapshotApplied: () => {},
      nextOperationId: (p) => `${p}-r2p203`,
      setNotice: (n) => {
        lastNotice = n;
      },
    });

    // 不抛异常、不进入失败分支
    await expect(writeOps.runRepoOperationExit('continue')).resolves.toBeUndefined();

    const task = activity.getState().tasks[0]!;
    expect(task.status).toBe('conflict');
    expect(task.lines.length).toBeGreaterThan(0);
    expect(
      task.lines.some((line) =>
        line.text.includes('CONFLICT (content): Merge conflict in step2.ts'),
      ),
    ).toBe(true);
    expect(activity.getSummary().failedCount).toBe(0);
    expect(activity.getSummary().conflictCount).toBe(1);
    expect(lastNotice).not.toBeNull();

    // 即使外部快照仍停留在重扫失败前的 readyStep1，工具栏摘要计数也与控制器摘要严格一致为 1
    const toolbarSummary = buildToolbarActivitySummary(activity.getState(), {
      activeRepoId: repoId,
      activeSnapshot: readyStep1,
    });
    expect(toolbarSummary.conflictCount).toBe(1);
    expect(toolbarSummary.failedCount).toBe(0);

    const panelHtml = render(Activity, {
      props: {
        controller: activity,
        open: true,
        selectedTaskId: task.taskId,
        activeRepoId: repoId,
        activeSnapshot: readyStep1,
      },
    }).body;
    expect(panelHtml).toContain('CONFLICT (content): Merge conflict in step2.ts');
    expect(panelHtml).not.toContain('本次操作未产生终端输出');

    activity.dispose();
  });

  it('failTask 与冲突路径共享脱敏去重诊断提取逻辑：details 为 null 时终端日志不为空且自动脱敏凭据', () => {
    const activity = createActivityController({ activeRepoId: 'repo-r2p203-fail' });
    const failTaskRecord = activity.startTask({
      operationId: 'op-fail-shared-log',
      repoId: 'repo-r2p203-fail',
      title: 'Continue Operation (Merging)',
      operationType: 'operation_exit',
    });

    activity.failTask(failTaskRecord.taskId, {
      code: 'GitCliFailed',
      message:
        'git merge --continue failed: fatal: auth failed Bearer secret-live-token-99999',
      retryable: false,
      details: null,
    });

    const finished = activity.getTask(failTaskRecord.taskId)!;
    expect(finished.status).toBe('failed');
    expect(finished.lines.length).toBeGreaterThan(0);
    const joined = finished.lines.map((l) => l.text).join('\n');
    expect(joined).toContain('git merge --continue failed');
    expect(joined).not.toContain('secret-live-token-99999');

    // 去重验证：stderr 与 diagnostic 含重复诊断时不重复输出
    const extracted = resolveErrorLogOutputs({
      code: 'GitCliFailed',
      message: 'fatal: merge rejected',
      retryable: false,
      details: {
        stderr: 'fatal: merge rejected',
        diagnostic: 'fatal: merge rejected',
      },
    });
    expect(extracted.stderrText).toBe('fatal: merge rejected');
    expect(extracted.systemMessage).toBeNull();

    activity.dispose();
  });
});

describe('目标 3（R2-P2-04）：特殊文件名触发宽泛 reason: "conflict" 时优先识别标准 Checkout 覆盖拒绝', () => {
  it('docs/Unresolved conflict.md 与 docs/unmerged files.md 经真实 Rust branch_errors.rs 返回 reason="conflict" 时准确归类为覆盖保护', () => {
    const cleanSnap = makeSnapshot({
      repoId: 'repo-r2p204',
      operationKind: 'None',
      conflictCount: 0,
      conflictedPaths: [],
    });

    const trickyFiles = [
      'docs/Unresolved conflict.md',
      'docs/unmerged files.md',
      'notes/CONFLICT (content) draft.txt',
    ];

    for (const filePath of trickyFiles) {
      // 严格按 src-tauri/src/git/cli_writer/branch_errors.rs:107-119 实际结构构造
      const gitStderr = [
        'error: Your local changes to the following files would be overwritten by checkout:',
        `\t${filePath}`,
        'Please commit your changes or stash them before you switch branches.',
        'Aborting',
      ].join('\n');
      const realRustErr: CommandError = {
        code: 'RepoConflict',
        message: `git checkout 发生冲突：${gitStderr}`,
        retryable: false,
        details: {
          reason: 'conflict',
          diagnostic: gitStderr,
        },
      };

      expect(classifyRepoConflictError(realRustErr, cleanSnap)).toBe(
        'dirty_worktree_overwrite',
      );
      expect(classifyRepoConflictError(realRustErr, null)).toBe(
        'dirty_worktree_overwrite',
      );
      expect(isDirtyWorktreeOverwriteError(realRustErr, cleanSnap)).toBe(true);
      expect(isRecoverableConflictError(realRustErr, cleanSnap)).toBe(false);
      expect(classifyBannerErrorKind(realRustErr, cleanSnap)).toBe(
        'local_changes_overwritten',
      );

      const bannerCard = buildStatusBannerModel(cleanSnap, realRustErr).error!;
      expect(bannerCard.kind).toBe('local_changes_overwritten');
      expect(bannerCard.title).toBe('工作区改动保护（操作被拒绝）');
      expect(bannerCard.codeLabel).toBe('本地改动保护');
      expect(bannerCard.guidance).not.toContain('未解决冲突');

      const notice = classifyBranchCommandError(
        'checkout',
        realRustErr,
        '检出 feature/other',
        cleanSnap,
      );
      expect(notice.category).toBe('rejected');
      expect(notice.title).toBe('工作区改动保护（操作被拒绝）');
      expect(notice.message).not.toContain('未解决冲突');
    }

    // 正向对照：若真实存在冲突文件计数与路径，即使文件名同样为 docs/Unresolved conflict.md 仍正确识别为可恢复冲突
    const realConflictSameFilename: CommandError = {
      code: 'RepoConflict',
      message: 'git merge 进入冲突状态：CONFLICT (content): Merge conflict in docs/Unresolved conflict.md',
      retryable: false,
      details: {
        reason: 'merge_conflict',
        operationKind: 'Merging',
        conflictCount: 1,
        conflictedPaths: ['docs/Unresolved conflict.md'],
        diagnostic: 'CONFLICT (content): Merge conflict in docs/Unresolved conflict.md',
      },
    };
    expect(classifyRepoConflictError(realConflictSameFilename)).toBe(
      'recoverable_conflict',
    );
  });
});

describe('R3 定点收口回归：R3-P2-01 至 R3-P2-07 单元与组件验证', () => {
  it('R3-P2-01：零冲突 Pull 通知（failed 与 operation_pending）透传结构化类别至主壳，ShellNotices 与纯文本兜底均不误判为冲突待处理', async () => {
    const repoId = 'repo-r3-p2-01';
    const oid = '7777777777777777777777777777777777777777';
    const cleanSnap = makeSnapshot({ repoId, stateVersion: 1, headOid: oid });
    const mergingZeroSnap = makeSnapshot({
      repoId,
      stateVersion: 2,
      headOid: oid,
      operationKind: 'Merging',
      conflictCount: 0,
      conflictedPaths: [],
    });
    const refsV1 = makeRefs(repoId, oid, 1);
    const refsV2 = makeRefs(repoId, oid, 2);

    // 1. 场景 A（failed）：Pull 合并提交被 Hook 拒绝，停在零冲突 Merging
    const failedOutcome = classifySyncOperationOutcome({
      kind: 'pull',
      title: 'Git Pull (Merge)',
      response: {
        operationId: 'op-r3p201-failed',
        snapshot: mergingZeroSnap,
        refs: refsV2,
        rejectedNonFastForward: false,
        hasConflicts: true,
        diagnosticOutput: 'fatal: cannot conclude merge (hook rejected)',
        refreshFailed: false,
      },
      safeRefreshError: null,
    });
    expect(failedOutcome.businessOutcome).toBe('failed');
    expect(failedOutcome.notice.level).toBe('error');
    expect(failedOutcome.notice.category).toBe('error');
    // 纯文本兜底同样不得把「无未解决冲突文件」误判为 conflict
    const failedFallback = inferShellNoticeFromText(failedOutcome.noticeText);
    expect(failedFallback.category).not.toBe('conflict');
    expect(failedFallback.level).toBe('error');

    const failedHtml = render(ShellNotices, {
      props: {
        showRecovery: false,
        recoveryReason: null,
        notice: failedOutcome.notice,
        noticeMeta: failedOutcome.notice,
        onRecover: () => {},
        onDismissNotice: () => {},
      },
    }).body;
    expect(failedHtml).toContain('data-notice-level="error"');
    expect(failedHtml).toContain('data-notice-category="error"');
    expect(failedHtml).toContain('失败');
    expect(failedHtml).not.toContain('冲突待处理');

    // 2. 场景 B（operation_pending）：Pull 进入零冲突 Merging 待继续
    const pendingOutcome = classifySyncOperationOutcome({
      kind: 'pull',
      title: 'Git Pull (Merge)',
      response: {
        operationId: 'op-r3p201-pending',
        snapshot: mergingZeroSnap,
        refs: refsV2,
        rejectedNonFastForward: false,
        hasConflicts: false,
        diagnosticOutput: '',
        refreshFailed: false,
      },
      safeRefreshError: null,
    });
    expect(pendingOutcome.businessOutcome).toBe('operation_pending');
    expect(pendingOutcome.notice.level).toBe('warning');
    expect(pendingOutcome.notice.category).toBe('partial');
    const pendingFallback = inferShellNoticeFromText(pendingOutcome.noticeText);
    expect(pendingFallback.category).not.toBe('conflict');
    expect(pendingFallback.category).toBe('partial');

    const pendingHtml = render(ShellNotices, {
      props: {
        showRecovery: false,
        recoveryReason: null,
        notice: pendingOutcome.notice,
        noticeMeta: pendingOutcome.notice,
        onRecover: () => {},
        onDismissNotice: () => {},
      },
    }).body;
    expect(pendingHtml).toContain('data-notice-level="warning"');
    expect(pendingHtml).toContain('data-notice-category="partial"');
    expect(pendingHtml).toContain('提醒');
    expect(pendingHtml).not.toContain('冲突待处理');

    // 3. 端到端验证 createSyncOperations -> ShellViewState.setShellNotice -> ShellNotices
    for (const mode of ['failed', 'operation_pending'] as const) {
      repoStore.reset();
      const gen = repoStore.selectRepo(repoId);
      repoStore.applySnapshot(cleanSnap, { generation: gen });

      setIpcTransportAdapter({
        async invoke<T>(command: string): Promise<T> {
          if (command === IPC_COMMANDS.REPO_PULL) {
            const resp: SyncOperationResponse = {
              operationId: `op-sync-r3p201-${mode}`,
              snapshot: mergingZeroSnap,
              refs: refsV2,
              rejectedNonFastForward: false,
              hasConflicts: mode === 'failed',
              diagnosticOutput:
                mode === 'failed'
                  ? 'fatal: cannot conclude merge (hook rejected)'
                  : '',
              refreshFailed: false,
            };
            return resp as T;
          }
          throw new Error(`未预期的 IPC 命令：${command}`);
        },
      });

      const uiState = createShellViewState();
      const activity = createActivityController({ activeRepoId: repoId });
      activity.syncRepoSnapshot?.(cleanSnap, { setActive: true });
      const opState = createRepoOperationState();

      const syncOps = createSyncOperations({
        activityController: activity,
        sanitizeToolbarError: (e) => e,
        redactActivityText: (t) => t,
        isSameActiveRepoSession: (id, g) =>
          repoStore.activeRepoId === id && repoStore.selectionGeneration === g,
        isAnyOperationBusy: () => false,
        getActiveRepoRefs: () => refsV1,
        getActivePullStrategy: () => 'merge',
        repoOperationState: opState,
        setNotice: (notice: ShellNoticeInput) => {
          uiState.setShellNotice(notice);
        },
        switchToWorkingCopyView: () => {},
        loadRefsForActiveRepo: async () => refsV2,
        rescanRepoSnapshot: async () => mergingZeroSnap,
        applyTransactionalRepoAndRefs: ({ snapshot, capturedGen }) => ({
          snapshotApplied: repoStore.applySnapshot(snapshot, { generation: capturedGen }),
          refsApplied: true,
        }),
        cancelActiveSyncOperation: async () => false,
      });

      await syncOps.runSyncPull({ strategy: 'merge' });

      expect(uiState.activeShellNoticeMeta).not.toBeNull();
      expect(uiState.activeShellNoticeMeta!.category).not.toBe('conflict');
      expect(uiState.activeShellNoticeMeta!.category).toBe(
        mode === 'failed' ? 'error' : 'partial',
      );
      const rendered = render(ShellNotices, {
        props: {
          showRecovery: false,
          recoveryReason: null,
          notice: uiState.activeShellNoticeMeta ?? uiState.activeShellNotice,
          noticeMeta: uiState.activeShellNoticeMeta,
          onRecover: () => {},
          onDismissNotice: () => {},
        },
      }).body;
      expect(rendered).not.toContain('冲突待处理');
      expect(rendered).toContain(mode === 'failed' ? '失败' : '提醒');

      activity.dispose();
    }
  });

  it('R3-P2-02：Rust 双重错误包装（details.primaryDetails）完整保留零冲突证据与顶层恢复字段，前端重扫也失败时不误判冲突', async () => {
    const repoId = 'repo-r3-p2-02';
    const oid = '8888888888888888888888888888888888888888';
    const cleanSnap = makeSnapshot({ repoId, stateVersion: 1, headOid: oid });

    // 与 src-tauri/src/repo_manager/identity_verify.rs:91-159 + branch_errors.rs:78-101 一致的真实双重错误包装结构
    const doubleWrappedZeroConflictErr: CommandError = {
      code: 'RepoConflict',
      message:
        "Write operation 'branch-merge-1' failed (git merge 进入冲突状态：fatal: cannot conclude merge (commit rejected by policy)) and post-write rescan also failed (模拟写后重扫 IO 错误); recovery is required",
      retryable: true,
      details: {
        needsRecovery: true,
        writeSucceeded: false,
        operationId: 'branch-merge-1',
        reason: 'merge_conflict',
        primaryError:
          'git merge 进入冲突状态：fatal: cannot conclude merge (commit rejected by policy)',
        primaryErrorCode: 'RepoConflict',
        primaryDetails: {
          reason: 'merge_conflict',
          operationKind: 'Merging',
          conflictCount: 0,
          conflictedPaths: [],
          diagnostic: 'fatal: cannot conclude merge (commit rejected by policy)',
        },
        rescanError: '模拟写后重扫 IO 错误',
        rescanErrorCode: 'IoError',
        rescanDetails: null,
      },
      operationId: 'branch-merge-1',
    };

    // 1. 统一解包正确提取内层零冲突明细，且保留顶层恢复字段
    const extracted = extractPrimaryCommandErrorDetails(doubleWrappedZeroConflictErr);
    expect(extracted.hasExplicitZeroConflictDetails).toBe(true);
    expect(extracted.explicitConflictCount).toBe(0);
    expect(extracted.explicitConflictedPathsLength).toBe(0);
    expect(extracted.diagnostic).toBe(
      'fatal: cannot conclude merge (commit rejected by policy)',
    );
    const partial = parseBranchWritePartialOutcome(doubleWrappedZeroConflictErr);
    expect(partial.needsRecovery).toBe(true);
    expect(partial.writeSucceeded).toBe(false);

    // 2. 即使前端补偿重扫也失败（snapshot === null），也不误判为可恢复冲突
    expect(classifyRepoConflictError(doubleWrappedZeroConflictErr, null)).toBe(
      'other_failure',
    );
    expect(isRecoverableConflictError(doubleWrappedZeroConflictErr, null)).toBe(false);
    expect(classifyBannerErrorKind(doubleWrappedZeroConflictErr, null)).toBe('error');

    // 3. 正向对照：双重包装内层确有真实冲突文件时仍返回可恢复冲突
    const doubleWrappedRealConflictErr: CommandError = {
      ...doubleWrappedZeroConflictErr,
      details: {
        ...(doubleWrappedZeroConflictErr.details as Record<string, unknown>),
        primaryDetails: {
          reason: 'merge_conflict',
          operationKind: 'Merging',
          conflictCount: 1,
          conflictedPaths: ['app.ts'],
          diagnostic: 'CONFLICT (content): Merge conflict in app.ts',
        },
      },
    };
    expect(classifyRepoConflictError(doubleWrappedRealConflictErr, null)).toBe(
      'recoverable_conflict',
    );
    expect(isRecoverableConflictError(doubleWrappedRealConflictErr, null)).toBe(true);

    // 4. 端到端验证 createBranchMergeOperations：后端双重包装零冲突 + 前端补偿重扫失败 -> 失败而非冲突接管
    repoStore.reset();
    const gen = repoStore.selectRepo(repoId);
    repoStore.applySnapshot(cleanSnap, { generation: gen });

    setIpcTransportAdapter({
      async invoke<T>(command: string): Promise<T> {
        if (command === IPC_COMMANDS.REPO_MERGE_BRANCH) {
          throw doubleWrappedZeroConflictErr;
        }
        throw new Error(`未预期的 IPC 命令：${command}`);
      },
    });

    const activity = createActivityController({ activeRepoId: repoId });
    activity.syncRepoSnapshot?.(cleanSnap, { setActive: true });
    const opState = createRepoOperationState();
    let switchedToWorkingCopy = false;

    const mergeOps = createBranchMergeOperations({
      activityController: activity,
      sanitizeToolbarError: (e) => e,
      invokeCancelBackendOperation: async () => {},
      isSameActiveRepoSession: (id, g) =>
        repoStore.activeRepoId === id && repoStore.selectionGeneration === g,
      isAnyOperationBusy: () => false,
      repoOperationState: opState,
      setNotice: () => {},
      getHistoryRefName: () => null,
      setHistoryRefName: () => {},
      clearSelectedCommitOid: () => {},
      applyTransactionalRepoAndRefs: ({ snapshot, capturedGen }) => ({
        snapshotApplied: repoStore.applySnapshot(snapshot, { generation: capturedGen }),
        refsApplied: true,
      }),
      loadRefsForActiveRepo: async () => null,
      rescanRepoSnapshot: async () => {
        throw new Error('前端补偿重扫 IO 异常');
      },
      switchToWorkingCopyView: () => {
        switchedToWorkingCopy = true;
      },
      closeAllBranchDialogs: () => {},
      clearBranchDefaultStartPoint: () => {},
    });

    await expect(
      mergeOps.executeMergeOrRebaseBranch({
        mode: 'merge',
        refArg: 'refs/heads/feature/hook-blocked',
        displayRef: 'feature/hook-blocked',
      }),
    ).rejects.toMatchObject({ code: 'RepoConflict' });

    expect(switchedToWorkingCopy).toBe(false);
    expect(activity.getState().tasks[0]?.status).toBe('failed');
    expect(activity.getSummary().conflictCount).toBe(0);
    expect(activity.getSummary().failedCount).toBe(1);

    activity.dispose();
  });

  it('R3-P2-03：仅引用刷新失败（refreshFailed=true）不翻判 Pull 零冲突失败结果，且缺少可信快照时保守保留待补扫', () => {
    const repoId = 'repo-r3-p2-03';
    const oid = '9999999999999999999999999999999999999999';
    const mergingZeroSnap = makeSnapshot({
      repoId,
      stateVersion: 6,
      headOid: oid,
      operationKind: 'Merging',
      conflictCount: 0,
      conflictedPaths: [],
    });
    const refs = makeRefs(repoId, oid, 6);

    const outcomeRefreshOk = classifySyncOperationOutcome({
      kind: 'pull',
      title: 'Git Pull (Merge)',
      response: {
        operationId: 'op-r3p203-ok',
        snapshot: mergingZeroSnap,
        refs,
        rejectedNonFastForward: false,
        hasConflicts: true,
        diagnosticOutput: 'fatal: cannot conclude merge (hook rejected)',
        refreshFailed: false,
      },
      safeRefreshError: null,
    });

    const outcomeRefsRefreshFailed = classifySyncOperationOutcome({
      kind: 'pull',
      title: 'Git Pull (Merge)',
      response: {
        operationId: 'op-r3p203-rf',
        snapshot: mergingZeroSnap,
        refs,
        rejectedNonFastForward: false,
        hasConflicts: true,
        diagnosticOutput: 'fatal: cannot conclude merge (hook rejected)',
        refreshFailed: true,
        refreshError: '同步写入已成功，但后续引用树刷新失败',
      },
      safeRefreshError: '同步写入已成功，但后续引用树刷新失败',
    });

    // 相同零冲突快照与失败诊断下，refreshFailed=false 与 refreshFailed=true 业务结论严格一致，绝不翻判冲突
    expect(outcomeRefreshOk.businessOutcome).toBe('failed');
    expect(outcomeRefsRefreshFailed.businessOutcome).toBe('failed');
    expect(outcomeRefsRefreshFailed.markActivityAsFailed).toBe(true);
    expect(outcomeRefsRefreshFailed.hasRefreshFailure).toBe(true);
    expect(outcomeRefsRefreshFailed.notice.level).toBe('error');
    expect(outcomeRefsRefreshFailed.notice.category).toBe('error');

    // 缺少可信写后快照证据（仍停在 None 且无明确失败/冲突诊断，仅 refreshFailed + hasConflicts）-> 保守保留待补扫
    const staleCleanSnap = makeSnapshot({
      repoId,
      stateVersion: 5,
      headOid: oid,
      operationKind: 'None',
      conflictCount: 0,
      conflictedPaths: [],
    });
    const outcomeUncertain = classifySyncOperationOutcome({
      kind: 'pull',
      title: 'Git Pull (Merge)',
      response: {
        operationId: 'op-r3p203-uncertain',
        snapshot: staleCleanSnap,
        refs: makeRefs(repoId, oid, 5),
        rejectedNonFastForward: false,
        hasConflicts: true,
        diagnosticOutput: '',
        refreshFailed: true,
        refreshError: '同步写入已成功，但写后仓库快照刷新失败',
      },
      safeRefreshError: '同步写入已成功，但写后仓库快照刷新失败',
    });
    expect(outcomeUncertain.businessOutcome).toBe('operation_pending');
    expect(outcomeUncertain.hasRefreshFailure).toBe(true);
    expect(outcomeUncertain.notice.category).toBe('partial');
  });

  it('R3-P2-04：Continue/Skip 推进遇到正向冲突快照时，短提交摘要与本地化诊断均准确接管为冲突且保护性拒绝不被误判', async () => {
    const repoId = 'repo-r3-p2-04';
    const readyStep1 = makeSnapshot({
      repoId,
      stateVersion: 8,
      indexVersion: 4,
      operationKind: 'Rebasing',
      operationStep: 1,
      operationTotal: 2,
      conflictCount: 0,
      conflictedPaths: [],
      allowedActions: {
        hasStagedChanges: true,
        canCommit: false,
        canStage: false,
        canUnstage: true,
        canContinueOperation: true,
        canSkipOperation: true,
        canAbortOperation: true,
        canCreateBranchAtHead: true,
      },
    });
    const nextConflictSnap = makeSnapshot({
      repoId,
      stateVersion: 9,
      indexVersion: 5,
      operationKind: 'Rebasing',
      operationStep: 2,
      operationTotal: 2,
      conflictCount: 1,
      conflictedPaths: ['step2.ts'],
    });

    const cases = [
      {
        label: '短提交摘要（4 位 hex）',
        action: 'continue' as const,
        message: 'git rebase --continue: error: could not apply 9a8b... second step',
      },
      {
        label: '本地化中文 Git 诊断',
        action: 'continue' as const,
        message: 'git rebase --continue: 错误：不能应用 9a8b7c6... 第二步提交',
      },
      {
        label: 'Skip 本地化诊断触发下一冲突',
        action: 'skip' as const,
        message: 'git rebase --skip: 无法应用后续提交，存在冲突',
      },
    ];

    for (const tc of cases) {
      repoStore.reset();
      const gen = repoStore.selectRepo(repoId);
      repoStore.applySnapshot(readyStep1, { generation: gen });

      const backendErr: CommandError = {
        code: 'RepoConflict',
        message: tc.message,
        retryable: false,
        details: null,
      };

      // 纯判断：有正向冲突快照时直接接管
      expect(isRecoverableConflictError(backendErr, nextConflictSnap)).toBe(true);

      setIpcTransportAdapter({
        async invoke<T>(command: string): Promise<T> {
          if (command === IPC_COMMANDS.ACTION_DISPATCH) {
            throw backendErr;
          }
          throw new Error(`未预期的 IPC 命令：${command}`);
        },
      });

      const activity = createActivityController({ activeRepoId: repoId });
      activity.syncRepoSnapshot?.(readyStep1, { setActive: true });
      const opState = createRepoOperationState();
      const capturedNotices: ShellNoticeInput[] = [];

      const writeOps = createRepoWriteOperations({
        activityController: activity,
        repoOperationState: opState,
        invokeCancelBackendOperation: async () => {},
        isSameActiveRepoSession: (id, g) =>
          repoStore.activeRepoId === id && repoStore.selectionGeneration === g,
        rescanRepoSnapshot: async () => {
          repoStore.applySnapshot(nextConflictSnap, { generation: gen });
          return nextConflictSnap;
        },
        syncStoresAfterSnapshotApplied: () => {},
        nextOperationId: (p) => `${p}-r3p204`,
        setNotice: (n) => {
          capturedNotices.push(n);
        },
      });

      await expect(
        writeOps.runRepoOperationExit(tc.action),
      ).resolves.toBeUndefined();

      const task = activity.getState().tasks[0]!;
      expect(task.status, tc.label).toBe('conflict');
      expect(activity.getSummary().conflictCount, tc.label).toBe(1);
      expect(activity.getSummary().failedCount, tc.label).toBe(0);
      const latestNotice = capturedNotices.at(-1) ?? null;
      expect(latestNotice !== null && typeof latestNotice === 'object', tc.label).toBe(
        true,
      );
      if (latestNotice !== null && typeof latestNotice === 'object') {
        expect(latestNotice.category, tc.label).toBe('conflict');
      }

      activity.dispose();
    }

    // 反向保护：覆盖保护拒绝即便提供正向冲突快照也绝不接管为可恢复冲突
    const overwriteErr: CommandError = {
      code: 'RepoConflict',
      message:
        'git rebase --continue: error: Your local changes to the following files would be overwritten by merge:\n\tlocal.ts\nPlease commit your changes or stash them before you merge.',
      retryable: false,
      details: { reason: 'local_changes_would_be_overwritten' },
    };
    expect(isRecoverableConflictError(overwriteErr, nextConflictSnap)).toBe(false);

    // 缺少有效快照时：标准 4 位短摘要仍识别，非标准无冲突证据的拒绝不误判
    expect(
      isRecoverableConflictError(
        {
          code: 'RepoConflict',
          message: 'git rebase --continue: error: could not apply 9a8b... second step',
          retryable: false,
          details: null,
        },
        null,
      ),
    ).toBe(true);
    expect(
      isRecoverableConflictError(
        {
          code: 'RepoConflict',
          message: 'git rebase --continue: fatal: hook policy blocked commit',
          retryable: false,
          details: null,
        },
        null,
      ),
    ).toBe(false);
  });

  it('R3-P2-05：重扫失败后「清理已完成」仍保留冲突数与待补扫状态；打开外部已有冲突仓无历史任务时控制器与工具栏计数一致', () => {
    // 场景 1：真实冲突后写后重扫失败 -> 点击「清理已完成」删除历史任务 -> 冲突计数与 pendingRescanConflict 仍完整保留
    const repoId = 'repo-r3-p2-05-clear';
    const staleCleanV1 = makeSnapshot({
      repoId,
      stateVersion: 1,
      indexVersion: 1,
      operationKind: 'None',
      conflictCount: 0,
      conflictedPaths: [],
    });
    const freshCleanV2 = makeSnapshot({
      repoId,
      stateVersion: 2,
      indexVersion: 2,
      operationKind: 'None',
      conflictCount: 0,
      conflictedPaths: [],
    });

    const activity = createActivityController({ activeRepoId: repoId });
    activity.syncRepoSnapshot?.(staleCleanV1, { setActive: true });

    const conflictTask = activity.startTask({
      operationId: 'op-r3p205-clear',
      repoId,
      title: 'Merge feature/rescan-fail',
      operationType: 'branch_merge',
    });
    activity.markConflict(conflictTask.taskId, {
      code: 'RepoConflict',
      message: 'CONFLICT (content): Merge conflict in main.ts',
      retryable: false,
      details: {
        reason: 'merge_conflict',
        conflictCount: 1,
        conflictedPaths: ['main.ts'],
        diagnostic: 'CONFLICT (content): Merge conflict in main.ts',
      },
    });
    expect(activity.getSummary().conflictCount).toBe(1);
    expect(activity.getState().repoConflictTracking?.get(repoId)?.pendingRescanConflict).toBe(
      true,
    );

    // 清理已完成任务后，任务列表清空但待补扫冲突与计数仍为 1
    expect(activity.clearFinishedTasks()).toBe(1);
    expect(activity.getState().tasks.length).toBe(0);
    expect(activity.getState().repoConflictTracking?.get(repoId)?.pendingRescanConflict).toBe(
      true,
    );
    expect(activity.getSummary().conflictCount).toBe(1);
    expect(activity.getSummary().hasConflict).toBe(true);

    const toolbarAfterClear = buildToolbarActivitySummary(activity.getState(), {
      activeRepoId: repoId,
      activeSnapshot: staleCleanV1,
    });
    expect(toolbarAfterClear.conflictCount).toBe(1);
    expect(toolbarAfterClear.hasConflict).toBe(true);

    const panelHtmlAfterClear = render(Activity, {
      props: {
        controller: activity,
        open: true,
        activeRepoId: repoId,
        activeSnapshot: staleCleanV1,
      },
    }).body;
    expect(panelHtmlAfterClear).toContain('data-conflict-count="1"');
    expect(panelHtmlAfterClear).toContain('冲突待解决 1');

    // 后续真正补扫到更新版本的干净快照后，控制器与工具栏一致归零
    activity.syncRepoSnapshot?.(freshCleanV2, { setActive: true });
    expect(activity.getState().repoConflictTracking?.get(repoId)?.pendingRescanConflict).toBe(
      false,
    );
    expect(activity.getSummary().conflictCount).toBe(0);
    expect(
      buildToolbarActivitySummary(activity.getState(), {
        activeRepoId: repoId,
        activeSnapshot: freshCleanV2,
      }).conflictCount,
    ).toBe(0);
    activity.dispose();

    // 场景 2：直接打开外部 Git 已有冲突的仓库（尚无任何 Turret 历史任务）
    const externalRepoId = 'repo-r3-p2-05-external';
    const externalConflictSnap = makeSnapshot({
      repoId: externalRepoId,
      stateVersion: 3,
      indexVersion: 2,
      operationKind: 'Merging',
      conflictCount: 2,
      conflictedPaths: ['a.ts', 'b.ts'],
    });
    const extActivity = createActivityController({ activeRepoId: externalRepoId });
    extActivity.syncRepoSnapshot?.(externalConflictSnap, { setActive: true });

    const extCtrlSummary = extActivity.getSummary();
    const extToolbarSummary = buildToolbarActivitySummary(extActivity.getState(), {
      activeRepoId: externalRepoId,
      activeSnapshot: externalConflictSnap,
    });

    expect(extActivity.getState().tasks.length).toBe(0);
    expect(extCtrlSummary.conflictCount).toBe(1);
    expect(extCtrlSummary.hasConflict).toBe(true);
    expect(extCtrlSummary.pendingContinueCount).toBe(0);
    expect(extToolbarSummary.conflictCount).toBe(1);
    expect(extToolbarSummary.hasConflict).toBe(true);
    expect(extToolbarSummary.pendingContinueCount).toBe(0);

    const extToggleHtml = render(ToolbarActivityToggle, {
      props: {
        activityOpen: false,
        activityControlsId: 'turret-activity-panel',
        effectiveActivity: extToolbarSummary,
        onToggle: () => {},
      },
    }).body;
    expect(extToggleHtml).toContain('toolbar-activity-conflict-badge');
    expect(extToggleHtml).toContain('冲突 1');
    expect(extToggleHtml).not.toContain('toolbar-activity-pending-continue-badge');

    extActivity.dispose();
  });

  it('R3-P2-06：Activity 拒收乱序旧快照（v12 不被迟到 v10 覆盖），且外部恢复后再次产生新冲突不复活旧历史冲突任务', () => {
    const repoId = 'repo-r3-p2-06';

    // 1. 乱序旧快照拒收：先收 v12 干净快照，再收迟到 v10 Merging 快照（setActive: false）
    const cleanV12 = makeSnapshot({
      repoId,
      stateVersion: 12,
      indexVersion: 6,
      operationKind: 'None',
      conflictCount: 0,
      conflictedPaths: [],
    });
    const staleMergingV10 = makeSnapshot({
      repoId,
      stateVersion: 10,
      indexVersion: 4,
      operationKind: 'Merging',
      conflictCount: 0,
      conflictedPaths: [],
    });

    const activity = createActivityController({ activeRepoId: repoId });
    activity.syncRepoSnapshot?.(cleanV12, { setActive: true });
    expect(activity.getState().repoConflictTracking?.get(repoId)?.snapshotStateVersion).toBe(
      12,
    );

    activity.syncRepoSnapshot?.(staleMergingV10, { setActive: false });
    const trackingAfterStale = activity.getState().repoConflictTracking?.get(repoId);
    expect(trackingAfterStale?.snapshotStateVersion).toBe(12);
    expect(trackingAfterStale?.hasActiveOperation).toBe(false);
    expect(activity.getSummary().pendingContinueCount).toBe(0);
    expect(activity.getSummary().conflictCount).toBe(0);
    expect(
      buildToolbarActivitySummary(activity.getState(), {
        activeRepoId: repoId,
        activeSnapshot: staleMergingV10,
      }).pendingContinueCount,
    ).toBe(0);

    // 2. 外部恢复边界防复活：历史 Merge 冲突 -> 外部恢复干净（无 operation_exit 任务）-> 外部再次 Rebase 冲突
    const mergeConflictV13 = makeSnapshot({
      repoId,
      stateVersion: 13,
      indexVersion: 7,
      operationKind: 'Merging',
      conflictCount: 1,
      conflictedPaths: ['old.ts'],
    });
    const externalCleanV14 = makeSnapshot({
      repoId,
      stateVersion: 14,
      indexVersion: 8,
      operationKind: 'None',
      conflictCount: 0,
      conflictedPaths: [],
    });
    const externalRebaseConflictV15 = makeSnapshot({
      repoId,
      stateVersion: 15,
      indexVersion: 9,
      operationKind: 'Rebasing',
      conflictCount: 1,
      conflictedPaths: ['new-rebase.ts'],
    });

    const oldMergeTask = activity.startTask({
      operationId: 'op-r3p206-old-merge',
      repoId,
      title: 'Merge feature/old',
      operationType: 'branch_merge',
    });
    activity.syncRepoSnapshot?.(mergeConflictV13, { setActive: true });
    activity.markConflict(oldMergeTask.taskId, {
      code: 'RepoConflict',
      message: 'CONFLICT (content): Merge conflict in old.ts',
      retryable: false,
      details: {
        reason: 'merge_conflict',
        conflictCount: 1,
        conflictedPaths: ['old.ts'],
        diagnostic: 'CONFLICT (content): Merge conflict in old.ts',
      },
    });
    expect(
      resolveActivityTaskConflictDisplayState(
        activity.getTask(oldMergeTask.taskId)!,
        activity.getState().tasks,
        {
          activeRepoId: repoId,
          activeSnapshot: mergeConflictV13,
          repoConflictTracking: activity.getState().repoConflictTracking,
        },
      ),
    ).toBe('active_conflict');

    // 外部终端执行 git merge --abort，无任何 Turret operation_exit 任务
    activity.syncRepoSnapshot?.(externalCleanV14, { setActive: true });
    expect(activity.getSummary().conflictCount).toBe(0);
    expect(
      resolveActivityTaskConflictDisplayState(
        activity.getTask(oldMergeTask.taskId)!,
        activity.getState().tasks,
        {
          activeRepoId: repoId,
          activeSnapshot: externalCleanV14,
          repoConflictTracking: activity.getState().repoConflictTracking,
        },
      ),
    ).toBe('resolved_history');

    // 外部终端再次触发 Rebase 冲突：冲突计数反映当前真实冲突为 1，但旧 Merge 历史任务严禁复活为 active_conflict
    activity.syncRepoSnapshot?.(externalRebaseConflictV15, { setActive: true });
    expect(activity.getSummary().conflictCount).toBe(1);
    expect(
      buildToolbarActivitySummary(activity.getState(), {
        activeRepoId: repoId,
        activeSnapshot: externalRebaseConflictV15,
      }).conflictCount,
    ).toBe(1);
    expect(
      resolveActivityTaskConflictDisplayState(
        activity.getTask(oldMergeTask.taskId)!,
        activity.getState().tasks,
        {
          activeRepoId: repoId,
          activeSnapshot: externalRebaseConflictV15,
          repoConflictTracking: activity.getState().repoConflictTracking,
        },
      ),
    ).toBe('resolved_history');

    activity.selectTask(oldMergeTask.taskId);
    const panelHtml = render(Activity, {
      props: {
        controller: activity,
        open: true,
        selectedTaskId: oldMergeTask.taskId,
        activeRepoId: repoId,
        activeSnapshot: externalRebaseConflictV15,
      },
    }).body;
    expect(panelHtml).toContain('data-conflict-count="1"');
    expect(panelHtml).toContain('data-conflict-lifecycle="resolved_history"');
    expect(panelHtml).toContain('[历史冲突·已恢复]');

    activity.dispose();
  });

  it('R3-P2-07：Hook 路径含 unmerged files 不误判冲突，且覆盖保护错误卡片正文剥离「发生冲突」误导前缀并保留脱敏原始诊断', () => {
    const cleanSnap = makeSnapshot({
      repoId: 'repo-r3-p2-07',
      operationKind: 'None',
      conflictCount: 0,
      conflictedPaths: [],
    });

    // 1. Hook 报错文件名含 unmerged files / unresolved conflict，且零冲突明细 -> 绝不判冲突
    const hookFileDiag = 'fatal: hook rejected docs/unmerged files.md';
    expect(matchesStrictGitConflictDiagnosticText(hookFileDiag)).toBe(false);
    expect(
      matchesStrictGitConflictDiagnosticText(
        'fatal: hook rejected docs/unresolved conflict.md',
      ),
    ).toBe(false);

    const hookRejectedZeroErr: CommandError = {
      code: 'RepoConflict',
      message: `git merge 进入冲突状态：${hookFileDiag}`,
      retryable: false,
      details: {
        reason: 'merge_conflict',
        operationKind: 'Merging',
        conflictCount: 0,
        conflictedPaths: [],
        diagnostic: hookFileDiag,
      },
    };
    expect(classifyRepoConflictError(hookRejectedZeroErr, cleanSnap)).toBe(
      'other_failure',
    );
    expect(classifyRepoConflictError(hookRejectedZeroErr, null)).toBe('other_failure');
    expect(isRecoverableConflictError(hookRejectedZeroErr, null)).toBe(false);
    expect(classifyBannerErrorKind(hookRejectedZeroErr, cleanSnap)).toBe('error');

    const hookCard = buildStatusBannerModel(cleanSnap, hookRejectedZeroErr).error!;
    expect(hookCard.kind).toBe('error');
    expect(hookCard.message).not.toContain('进入冲突状态');
    expect(hookCard.message).toContain('fatal: hook rejected docs/unmerged files.md');

    // 2. 覆盖保护错误：Rust 包装前缀含「git checkout 发生冲突：」，错误卡片正文必须剥离该误导前缀并保留脱敏原始诊断
    const overwriteStderr = [
      'error: Your local changes to the following files would be overwritten by checkout:',
      '\tdocs/Unresolved conflict.md',
      'Please commit your changes or stash them before you switch branches.',
      'Aborting (token=Bearer secret-overwrite-token-12345)',
    ].join('\n');
    const overwriteWrappedErr: CommandError = {
      code: 'RepoConflict',
      message: `git checkout 发生冲突：${overwriteStderr}`,
      retryable: false,
      details: {
        reason: 'conflict',
        diagnostic: overwriteStderr,
      },
    };

    const formattedMsg = formatProtectiveRejectionDisplayMessage(overwriteWrappedErr);
    expect(formattedMsg).not.toContain('发生冲突');
    expect(formattedMsg).toContain(
      'Your local changes to the following files would be overwritten by checkout:',
    );

    const overwriteCard = buildStatusBannerModel(cleanSnap, overwriteWrappedErr).error!;
    expect(overwriteCard.kind).toBe('local_changes_overwritten');
    expect(overwriteCard.title).toBe('工作区改动保护（操作被拒绝）');
    expect(overwriteCard.message).not.toContain('发生冲突');
    expect(overwriteCard.message).toContain(
      'Your local changes to the following files would be overwritten by checkout:',
    );
    expect(overwriteCard.message).toContain('docs/Unresolved conflict.md');
    expect(overwriteCard.message).not.toContain('secret-overwrite-token-12345');
  });
});
