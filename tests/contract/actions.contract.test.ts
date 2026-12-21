import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { afterEach, describe, expect, it, vi } from 'vitest';
import {
  ACTION_CATALOG,
  TAURI_ACTION_EVENT_NAME,
  getActionById,
  normalizeShortcut,
  type ActionCategory,
  type ActionDefinition,
  type ActionRuntimeContext,
  type FocusScope,
} from '$lib/actions';
import {
  CURRENT_DELIVERED_WAVES,
  createActionsStore,
  evaluateActionEnablement,
  isActionImplemented,
  shouldInterceptShortcut,
} from '$stores/actions.svelte';

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const EXPECTED_ACTIONS_FIXTURE_PATH = path.resolve(
  __dirname,
  '../fixtures/contracts/actions-expected.json',
);

interface ExpectedActionFixtureEntry {
  order: number;
  id: string;
  category: ActionCategory;
  macMenuPath: string[];
  winMenuPath: string[];
  macosShortcut: string | null;
  windowsShortcut: string | null;
  focusScope: FocusScope[];
  when: ActionDefinition['enabledWhen'];
  textInputPriority: ActionDefinition['textInputPriority'];
  checkable: boolean;
  implementedInWave: string;
  eventId: string;
  cancellable: boolean;
}

interface ExpectedActionsFixture {
  version: string;
  tauriEventName: string;
  expectedCount: number;
  actions: ExpectedActionFixtureEntry[];
}

const EXPECTED_ACTIONS_FIXTURE: ExpectedActionsFixture = JSON.parse(
  fs.readFileSync(EXPECTED_ACTIONS_FIXTURE_PATH, 'utf8'),
) as ExpectedActionsFixture;

const ALL_CATEGORIES: readonly ActionCategory[] = [
  'application',
  'file',
  'edit',
  'view',
  'repository',
  'branch',
  'remote',
  'window',
  'help',
  'settings',
];

function makeContext(overrides: Partial<ActionRuntimeContext> = {}): ActionRuntimeContext {
  return {
    focusScope: 'working_copy',
    isTextInputFocused: false,
    hasRepo: true,
    hasSelection: true,
    hasStagedChanges: true,
    hasUnstagedChanges: true,
    hasActiveOperation: true,
    hasUpstream: true,
    isBusy: false,
    ...overrides,
  };
}

function scopesOverlap(a: readonly FocusScope[], b: readonly FocusScope[]): boolean {
  if (a.includes('global') || b.includes('global')) {
    return true;
  }
  return a.some((scope) => b.includes(scope));
}

function requireAction(id: string): ActionDefinition {
  const action = getActionById(id);
  expect(action, `Missing expected action "${id}" in ACTION_CATALOG`).toBeDefined();
  return action!;
}

function createMockKeyboardEvent(
  overrides: Partial<
    Pick<
      KeyboardEvent,
      'key' | 'code' | 'metaKey' | 'ctrlKey' | 'altKey' | 'shiftKey' | 'preventDefault'
    >
  >,
): KeyboardEvent {
  return {
    bubbles: false,
    cancelBubble: false,
    cancelable: true,
    composed: false,
    currentTarget: null,
    defaultPrevented: false,
    eventPhase: 0,
    isTrusted: false,
    returnValue: true,
    srcElement: null,
    target: null,
    timeStamp: 0,
    type: 'keydown',
    composedPath: () => [],
    initEvent: () => {},
    preventDefault: overrides.preventDefault ?? (() => {}),
    stopImmediatePropagation: () => {},
    stopPropagation: () => {},
    NONE: 0,
    CAPTURING_PHASE: 1,
    AT_TARGET: 2,
    BUBBLING_PHASE: 3,
    detail: 0,
    view: null,
    which: 0,
    initUIEvent: () => {},
    altKey: overrides.altKey ?? false,
    charCode: 0,
    code: overrides.code ?? '',
    ctrlKey: overrides.ctrlKey ?? false,
    isComposing: false,
    key: overrides.key ?? '',
    keyCode: 0,
    location: 0,
    metaKey: overrides.metaKey ?? false,
    repeat: false,
    shiftKey: overrides.shiftKey ?? false,
    getModifierState: () => false,
    initKeyboardEvent: () => {},
    DOM_KEY_LOCATION_STANDARD: 0,
    DOM_KEY_LOCATION_LEFT: 1,
    DOM_KEY_LOCATION_RIGHT: 2,
    DOM_KEY_LOCATION_NUMPAD: 3,
  };
}

describe('10P Dual-Platform Action Catalog Contracts', () => {
  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it('has empty bidirectional diff against frozen tests/fixtures/contracts/actions-expected.json', () => {
    expect(TAURI_ACTION_EVENT_NAME).toBe(EXPECTED_ACTIONS_FIXTURE.tauriEventName);
    expect(TAURI_ACTION_EVENT_NAME).toMatch(/^[A-Za-z0-9\-/:_]+$/);
    expect(ACTION_CATALOG).toHaveLength(EXPECTED_ACTIONS_FIXTURE.expectedCount);
    expect(EXPECTED_ACTIONS_FIXTURE.actions).toHaveLength(EXPECTED_ACTIONS_FIXTURE.expectedCount);

    const catalogIds = new Set(ACTION_CATALOG.map((action) => action.id));
    const expectedIds = new Set(EXPECTED_ACTIONS_FIXTURE.actions.map((entry) => entry.id));

    const extraInCatalog = [...catalogIds].filter((id) => !expectedIds.has(id));
    const missingFromCatalog = [...expectedIds].filter((id) => !catalogIds.has(id));

    expect(extraInCatalog, 'Unexpected extra actions in ACTION_CATALOG').toEqual([]);
    expect(missingFromCatalog, 'Missing expected actions in ACTION_CATALOG').toEqual([]);

    EXPECTED_ACTIONS_FIXTURE.actions.forEach((expected, index) => {
      expect(expected.order).toBe(index + 1);
      expect(ACTION_CATALOG[index]?.id).toBe(expected.id);

      const actual = requireAction(expected.id);
      expect(actual.category).toBe(expected.category);
      expect(actual.macosMenuPath).toEqual(expected.macMenuPath);
      expect(actual.windowsMenuPath).toEqual(expected.winMenuPath);
      expect(actual.macosShortcut).toBe(expected.macosShortcut);
      expect(actual.windowsShortcut).toBe(expected.windowsShortcut);
      expect(actual.focusScopes).toEqual(expected.focusScope);
      expect(actual.enabledWhen).toEqual(expected.when);
      expect(actual.textInputPriority).toBe(expected.textInputPriority);
      expect(actual.checkable).toBe(expected.checkable);
      expect(actual.implementedInWave).toBe(expected.implementedInWave);
      expect(actual.eventId).toBe(expected.eventId);
      expect(actual.cancellable).toBe(expected.cancellable);
    });
  });

  it('covers all 10 ActionCategory values with non-empty catalog', () => {
    expect(ACTION_CATALOG.length).toBeGreaterThanOrEqual(ALL_CATEGORIES.length);

    const presentCategories = new Set(ACTION_CATALOG.map((action) => action.category));
    for (const category of ALL_CATEGORIES) {
      expect(presentCategories.has(category), `Missing category: ${category}`).toBe(true);
    }
    expect(presentCategories.size).toBe(ALL_CATEGORIES.length);
  });

  it('guarantees unique id, Tauri 2.13.1 legal eventId without dots, lookup parity, and non-empty menu paths', () => {
    const seenIds = new Set<string>();
    const seenEventIds = new Set<string>();

    for (const action of ACTION_CATALOG) {
      expect(action.id.trim().length).toBeGreaterThan(0);
      expect(seenIds.has(action.id), `Duplicate action id: ${action.id}`).toBe(false);
      seenIds.add(action.id);

      expect(action.eventId.trim().length).toBeGreaterThan(0);
      expect(seenEventIds.has(action.eventId), `Duplicate eventId: ${action.eventId}`).toBe(false);
      seenEventIds.add(action.eventId);
      expect(action.eventId).not.toContain('.');
      expect(action.eventId).toMatch(/^[A-Za-z0-9\-/:_]+$/);
      expect(action.eventId).toBe(`turret:action:${action.id.replaceAll('.', '/')}`);

      expect(action.macosMenuPath.length).toBeGreaterThan(0);
      expect(action.windowsMenuPath.length).toBeGreaterThan(0);
      for (const segment of [...action.macosMenuPath, ...action.windowsMenuPath]) {
        expect(segment.trim().length).toBeGreaterThan(0);
      }

      expect(action.focusScopes.length).toBeGreaterThan(0);
      expect(getActionById(action.id)).toBe(action);
    }
  });

  it('has zero shortcut collisions on macOS and Windows within overlapping focusScopes', () => {
    for (let i = 0; i < ACTION_CATALOG.length; i += 1) {
      for (let j = i + 1; j < ACTION_CATALOG.length; j += 1) {
        const left = ACTION_CATALOG[i];
        const right = ACTION_CATALOG[j];
        if (!scopesOverlap(left.focusScopes, right.focusScopes)) {
          continue;
        }

        if (left.macosShortcut !== null && right.macosShortcut !== null) {
          expect(
            normalizeShortcut(left.macosShortcut),
            `macOS shortcut collision between ${left.id} and ${right.id}`,
          ).not.toBe(normalizeShortcut(right.macosShortcut));
        }

        if (left.windowsShortcut !== null && right.windowsShortcut !== null) {
          expect(
            normalizeShortcut(left.windowsShortcut),
            `Windows shortcut collision between ${left.id} and ${right.id}`,
          ).not.toBe(normalizeShortcut(right.windowsShortcut));
        }
      }
    }
  });

  it('locks exact fixed Tower dual-platform shortcuts and normalization', () => {
    const fixedShortcuts: ReadonlyArray<{
      id: string;
      macos: string;
      windows: string;
      textInputPriority?: ActionDefinition['textInputPriority'];
    }> = [
      {
        id: 'repo.open_quickly',
        macos: 'Cmd+Shift+O',
        windows: 'Ctrl+O',
      },
      {
        id: 'app.quick_actions',
        macos: 'Cmd+Shift+A',
        windows: 'Alt+Shift+A',
      },
      {
        id: 'working_copy.stage_all',
        macos: 'Cmd+Shift+E',
        windows: 'Ctrl+Shift+A',
      },
      {
        id: 'composer.ai_generate',
        macos: 'Cmd+Shift+G',
        windows: 'Ctrl+Shift+G',
      },
      {
        id: 'edit.undo',
        macos: 'Cmd+Z',
        windows: 'Ctrl+Z',
        textInputPriority: 'native_first',
      },
    ];

    for (const expected of fixedShortcuts) {
      const action = requireAction(expected.id);
      expect(action.macosShortcut).toBe(expected.macos);
      expect(action.windowsShortcut).toBe(expected.windows);
      if (expected.textInputPriority !== undefined) {
        expect(action.textInputPriority).toBe(expected.textInputPriority);
      }
    }

    expect(normalizeShortcut('shift+cmd+o')).toBe('Cmd+Shift+O');
    expect(normalizeShortcut('Alt + Shift + a')).toBe('Alt+Shift+A');
    expect(normalizeShortcut('control+enter')).toBe('Ctrl+Enter');
    expect(normalizeShortcut(' ')).toBe('Space');
  });

  it('enforces text-input priority and focus-scope orthogonality', () => {
    const editUndo = requireAction('edit.undo');
    const aiGenerate = requireAction('composer.ai_generate');
    const repoCommit = requireAction('repo.commit');
    const stageAll = requireAction('working_copy.stage_all');

    expect(
      shouldInterceptShortcut(
        editUndo,
        makeContext({ focusScope: 'composer', isTextInputFocused: true }),
      ),
    ).toBe(false);
    expect(
      shouldInterceptShortcut(
        editUndo,
        makeContext({ focusScope: 'text_input', isTextInputFocused: true }),
      ),
    ).toBe(false);
    expect(
      shouldInterceptShortcut(
        editUndo,
        makeContext({ focusScope: 'working_copy', isTextInputFocused: false }),
      ),
    ).toBe(true);

    expect(
      shouldInterceptShortcut(
        aiGenerate,
        makeContext({ focusScope: 'composer', isTextInputFocused: true }),
      ),
    ).toBe(true);
    expect(
      shouldInterceptShortcut(
        repoCommit,
        makeContext({ focusScope: 'composer', isTextInputFocused: true }),
      ),
    ).toBe(true);
    expect(
      shouldInterceptShortcut(
        repoCommit,
        makeContext({ focusScope: 'sidebar', isTextInputFocused: false }),
      ),
    ).toBe(false);

    expect(
      shouldInterceptShortcut(
        stageAll,
        makeContext({ focusScope: 'working_copy', isTextInputFocused: true }),
      ),
    ).toBe(false);
    expect(
      shouldInterceptShortcut(
        stageAll,
        makeContext({ focusScope: 'composer', isTextInputFocused: true }),
      ),
    ).toBe(false);
    expect(
      shouldInterceptShortcut(
        stageAll,
        makeContext({ focusScope: 'working_copy', isTextInputFocused: false }),
      ),
    ).toBe(true);
  });

  it('enforces handler existence, exclusive view selection, exception safety, unregistering, and shortcut non-interception', async () => {
    const fullCtx = makeContext();
    expect(CURRENT_DELIVERED_WAVES.has('10P')).toBe(true);

    for (const action of ACTION_CATALOG) {
      if (!isActionImplemented(action)) {
        expect(
          evaluateActionEnablement(action, fullCtx),
          `Unimplemented action ${action.id} (${action.implementedInWave}) must be disabled in 10P`,
        ).toBe(false);
      } else {
        expect(evaluateActionEnablement(action, fullCtx)).toBe(true);
      }
    }

    const store = createActionsStore();

    // Unimplemented actions reject without running handlers
    for (const unimplementedId of [
      'repo.commit',
      'composer.ai_generate',
      'working_copy.stage_all',
      'file.open_repo',
    ]) {
      let fakeHandlerInvoked = false;
      const unregister = store.registerHandler(unimplementedId, () => {
        fakeHandlerInvoked = true;
      });
      const result = await store.dispatchAction(unimplementedId, fullCtx);
      unregister();

      expect(fakeHandlerInvoked).toBe(false);
      expect(result.executed).toBe(false);
      expect(result.reason).toBe('not_implemented');
      expect(result.error?.code).toBe('NotImplemented');
    }

    // Unknown action returns not_found
    const unknownRes = await store.dispatchAction('unknown.action', fullCtx);
    expect(unknownRes.executed).toBe(false);
    expect(unknownRes.reason).toBe('not_found');

    // Implemented 10P action WITHOUT a registered handler must NOT report executed: true
    expect(store.hasHandler('view.working_copy')).toBe(false);
    expect(store.canExecute('view.working_copy', fullCtx)).toBe(false);
    const noHandlerResult = await store.dispatchAction('view.working_copy', fullCtx);
    expect(noHandlerResult.executed).toBe(false);
    expect(noHandlerResult.reason).toBe('no_handler');

    // Keyboard shortcut without registered handler must NOT call preventDefault
    vi.stubGlobal('navigator', {
      platform: 'MacIntel',
      userAgent: 'Mozilla/5.0 (Macintosh; Intel Mac OS X)',
    });
    let prevented = false;
    const fakeKeyEvent = createMockKeyboardEvent({
      key: '1',
      code: 'Digit1',
      metaKey: true,
      ctrlKey: false,
      altKey: false,
      shiftKey: false,
      preventDefault() {
        prevented = true;
      },
    });
    const keyNoHandler = await store.handleKeyDown(fakeKeyEvent, fullCtx);
    expect(prevented).toBe(false);
    expect(keyNoHandler).toEqual({
      actionId: 'view.working_copy',
      executed: false,
      reason: 'no_handler',
    });

    // Handler exception does not report success and keeps checked state untouched
    const unregisterFaulty = store.registerHandler('view.working_copy', () => {
      throw new Error('boom');
    });
    const faultyResult = await store.dispatchAction('view.working_copy', fullCtx);
    expect(faultyResult.executed).toBe(false);
    expect(faultyResult.reason).toBe('handler_error');
    expect(faultyResult.error?.message).toBe('boom');
    expect(store.isChecked('view.working_copy')).toBe(true);
    unregisterFaulty();

    // Exclusive view selection: repeated triggers keep view.working_copy checked and run handler every time
    let workingCopyHandlerCalls = 0;
    const unregisterWc = store.registerHandler('view.working_copy', () => {
      workingCopyHandlerCalls += 1;
    });
    expect(store.canExecute('view.working_copy', fullCtx)).toBe(true);

    const firstWc = await store.dispatchAction('view.working_copy', fullCtx);
    const secondWc = await store.dispatchAction('view.working_copy', fullCtx);
    expect(firstWc).toEqual({ actionId: 'view.working_copy', executed: true });
    expect(secondWc).toEqual({ actionId: 'view.working_copy', executed: true });
    expect(workingCopyHandlerCalls).toBe(2);
    expect(store.isChecked('view.working_copy')).toBe(true);

    // Keyboard dispatch works once handler is registered
    const keyWithHandler = await store.handleKeyDown(fakeKeyEvent, fullCtx);
    expect(prevented).toBe(true);
    expect(keyWithHandler).toEqual({ actionId: 'view.working_copy', executed: true });
    expect(workingCopyHandlerCalls).toBe(3);

    // Unregistering revokes execution cleanly
    unregisterWc();
    const afterUnregister = await store.dispatchAction('view.working_copy', fullCtx);
    expect(afterUnregister.executed).toBe(false);
    expect(afterUnregister.reason).toBe('no_handler');
  });

  describe.each([
    {
      platformName: 'macOS' as const,
      navigatorPlatform: 'MacIntel',
      navigatorUserAgent: 'Mozilla/5.0 (Macintosh; Intel Mac OS X 14_0)',
      primaryMetaKey: true,
      primaryCtrlKey: false,
      expectedQuickActionsShortcut: 'Cmd+Shift+A',
      expectedStageAllShortcut: 'Cmd+Shift+E',
      expectedOpenQuicklyShortcut: 'Cmd+Shift+O',
      quickActionsEvent: {
        key: 'a',
        code: 'KeyA',
        metaKey: true,
        ctrlKey: false,
        altKey: false,
        shiftKey: true,
      },
      stageAllEvent: {
        key: 'e',
        code: 'KeyE',
        metaKey: true,
        ctrlKey: false,
        altKey: false,
        shiftKey: true,
      },
      openQuicklyEvent: {
        key: 'o',
        code: 'KeyO',
        metaKey: true,
        ctrlKey: false,
        altKey: false,
        shiftKey: true,
      },
    },
    {
      platformName: 'Windows' as const,
      navigatorPlatform: 'Win32',
      navigatorUserAgent: 'Mozilla/5.0 (Windows NT 10.0; Win64; x64)',
      primaryMetaKey: false,
      primaryCtrlKey: true,
      expectedQuickActionsShortcut: 'Alt+Shift+A',
      expectedStageAllShortcut: 'Ctrl+Shift+A',
      expectedOpenQuicklyShortcut: 'Ctrl+O',
      quickActionsEvent: {
        key: 'a',
        code: 'KeyA',
        metaKey: false,
        ctrlKey: false,
        altKey: true,
        shiftKey: true,
      },
      stageAllEvent: {
        key: 'a',
        code: 'KeyA',
        metaKey: false,
        ctrlKey: true,
        altKey: false,
        shiftKey: true,
      },
      openQuicklyEvent: {
        key: 'o',
        code: 'KeyO',
        metaKey: false,
        ctrlKey: true,
        altKey: false,
        shiftKey: false,
      },
    },
  ])('Dual-Platform Keyboard Dispatch ($platformName)', (platformCase) => {
    it('routes view.working_copy, yields edit.undo on text focus, leaves file.close_window unintercepted, and isolates platform-specific shortcuts', async () => {
      vi.stubGlobal('navigator', {
        platform: platformCase.navigatorPlatform,
        userAgent: platformCase.navigatorUserAgent,
      });

      const store = createActionsStore();
      const ctx = makeContext();
      let workingCopyCalls = 0;
      const unregisterWorkingCopy = store.registerHandler('view.working_copy', () => {
        workingCopyCalls += 1;
      });

      // view.working_copy: Cmd+1 (macOS) vs Ctrl+1 (Windows)
      let workingCopyPrevented = false;
      const wcRes = await store.handleKeyDown(
        createMockKeyboardEvent({
          key: '1',
          code: 'Digit1',
          metaKey: platformCase.primaryMetaKey,
          ctrlKey: platformCase.primaryCtrlKey,
          preventDefault() {
            workingCopyPrevented = true;
          },
        }),
        ctx,
      );
      expect(workingCopyPrevented).toBe(true);
      expect(wcRes).toEqual({ actionId: 'view.working_copy', executed: true });
      expect(workingCopyCalls).toBe(1);

      // Opposite platform modifier must NOT trigger view.working_copy
      let wrongModPrevented = false;
      const wrongModRes = await store.handleKeyDown(
        createMockKeyboardEvent({
          key: '1',
          code: 'Digit1',
          metaKey: !platformCase.primaryMetaKey,
          ctrlKey: !platformCase.primaryCtrlKey,
          preventDefault() {
            wrongModPrevented = true;
          },
        }),
        ctx,
      );
      expect(wrongModPrevented).toBe(false);
      expect(wrongModRes).toBeNull();

      // edit.undo: Cmd+Z (macOS) vs Ctrl+Z (Windows) yields to native text editing when input focused
      let undoPrevented = false;
      const undoRes = await store.handleKeyDown(
        createMockKeyboardEvent({
          key: 'z',
          code: 'KeyZ',
          metaKey: platformCase.primaryMetaKey,
          ctrlKey: platformCase.primaryCtrlKey,
          preventDefault() {
            undoPrevented = true;
          },
        }),
        makeContext({ focusScope: 'composer', isTextInputFocused: true }),
      );
      expect(undoPrevented).toBe(false);
      expect(undoRes).toEqual({
        actionId: 'edit.undo',
        executed: false,
        reason: 'yielded_to_text_input',
      });

      // file.close_window: Cmd+W (macOS) vs Ctrl+W (Windows) without handler must not call preventDefault or return executed: true
      let closePrevented = false;
      const closeRes = await store.handleKeyDown(
        createMockKeyboardEvent({
          key: 'w',
          code: 'KeyW',
          metaKey: platformCase.primaryMetaKey,
          ctrlKey: platformCase.primaryCtrlKey,
          preventDefault() {
            closePrevented = true;
          },
        }),
        ctx,
      );
      expect(closePrevented).toBe(false);
      expect(closeRes).toEqual({
        actionId: 'file.close_window',
        executed: false,
        reason: 'no_handler',
      });
      expect(closeRes?.executed).toBe(false);

      // Platform-unique shortcuts contract & non-interception while unimplemented in 10P
      const quickActions = requireAction('app.quick_actions');
      const stageAll = requireAction('working_copy.stage_all');
      const openQuickly = requireAction('repo.open_quickly');

      if (platformCase.platformName === 'macOS') {
        expect(quickActions.macosShortcut).toBe(platformCase.expectedQuickActionsShortcut);
        expect(stageAll.macosShortcut).toBe(platformCase.expectedStageAllShortcut);
        expect(openQuickly.macosShortcut).toBe(platformCase.expectedOpenQuicklyShortcut);
      } else {
        expect(quickActions.windowsShortcut).toBe(platformCase.expectedQuickActionsShortcut);
        expect(stageAll.windowsShortcut).toBe(platformCase.expectedStageAllShortcut);
        expect(openQuickly.windowsShortcut).toBe(platformCase.expectedOpenQuicklyShortcut);
      }

      for (const uniqueEvent of [
        platformCase.quickActionsEvent,
        platformCase.stageAllEvent,
        platformCase.openQuicklyEvent,
      ]) {
        let preventedUnique = false;
        const res = await store.handleKeyDown(
          createMockKeyboardEvent({
            ...uniqueEvent,
            preventDefault() {
              preventedUnique = true;
            },
          }),
          ctx,
        );
        expect(preventedUnique).toBe(false);
        expect(res).toBeNull();
      }

      unregisterWorkingCopy();
    });
  });
});
