import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { shouldAllowContextMenu } from '../../src/main';
import { createActionsStore } from '$stores/actions.svelte';
import { createRepoStore } from '$stores/repo.svelte';

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const REPO_ROOT = path.resolve(__dirname, '../..');

type MockKeyboardEventInit = Partial<
  Pick<
    KeyboardEvent,
    'key' | 'code' | 'metaKey' | 'ctrlKey' | 'altKey' | 'shiftKey' | 'preventDefault'
  >
>;

/** 构造与 DOM KeyboardEvent 结构完全兼容的测试事件对象（不依赖浏览器全局构造器，且无需类型断言） */
function createMockKeyboardEvent(init: MockKeyboardEventInit): KeyboardEvent {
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
    preventDefault: init.preventDefault ?? (() => {}),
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
    altKey: init.altKey ?? false,
    charCode: 0,
    code: init.code ?? '',
    ctrlKey: init.ctrlKey ?? false,
    isComposing: false,
    key: init.key ?? '',
    keyCode: 0,
    location: 0,
    metaKey: init.metaKey ?? false,
    repeat: false,
    shiftKey: init.shiftKey ?? false,
    getModifierState: () => false,
    initKeyboardEvent: () => {},
    DOM_KEY_LOCATION_STANDARD: 0,
    DOM_KEY_LOCATION_LEFT: 1,
    DOM_KEY_LOCATION_RIGHT: 2,
    DOM_KEY_LOCATION_NUMPAD: 3,
  };
}

describe('10P UI Shell Smoke & Desktop Interaction Policy', () => {
  it('renders required Tower 3-column slots, sidebar sections, focus scopes, and unified CSS tokens in App.svelte & app.css', () => {
    const appSvelte = fs.readFileSync(path.join(REPO_ROOT, 'src/App.svelte'), 'utf8');
    const appCss = fs.readFileSync(path.join(REPO_ROOT, 'src/app.css'), 'utf8');
    const indexHtml = fs.readFileSync(path.join(REPO_ROOT, 'index.html'), 'utf8');

    expect(indexHtml).toContain('<div id="app"></div>');
    expect(indexHtml).toContain('/src/main.ts');

    const requiredTestIds = [
      'toolbar-slot',
      'activity-slot',
      'workspace-columns',
      'sidebar-slot',
      'splitter-left-center',
      'center-slot',
      'working-copy-split',
      'status-banner-slot',
      'composer-slot',
      'splitter-working-copy',
      'file-list-slot',
      'splitter-center-right',
      'right-slot',
      'diff-viewer-slot',
      'statusbar-slot',
    ];
    for (const testId of requiredTestIds) {
      expect(appSvelte, `Missing data-testid="${testId}" in App.svelte`).toContain(
        `data-testid="${testId}"`,
      );
    }

    for (const heading of ['WORKSPACE', 'BRANCHES', 'REMOTES', 'TAGS', 'SUBMODULES']) {
      expect(appSvelte).toContain(heading);
    }

    // Unified proportional layout tokens and non-clipping 900px minimum constraints
    expect(appCss).toContain('--sidebar-width: 240px');
    expect(appCss).toContain('--right-panel-width: 480px');
    expect(appCss).toContain('--sidebar-ratio: 0.1875');
    expect(appCss).toContain('--middle-ratio: 0.4375');
    expect(appCss).toContain('--right-ratio: 0.375');
    expect(appCss).toContain('--working-copy-composer-ratio: 0.28');
    expect(appCss).toContain('overscroll-behavior: none');
    expect(appCss).toContain('user-select: none');

    const parsePxToken = (tokenName: string): number => {
      const match = new RegExp(`${tokenName}:\\s*(\\d+(?:\\.\\d+)?)px`).exec(appCss);
      expect(match, `Missing pixel token ${tokenName} in app.css`).not.toBeNull();
      return Number(match![1]);
    };

    const sidebarMin = parsePxToken('--sidebar-min-width');
    const centerMin = parsePxToken('--center-min-width');
    const rightMin = parsePxToken('--right-panel-min-width');
    const splitterSize = parsePxToken('--splitter-size');
    expect(sidebarMin).toBe(160);
    expect(centerMin).toBe(280);
    expect(rightMin).toBe(260);
    expect(splitterSize).toBe(1);
    expect(sidebarMin + centerMin + rightMin + splitterSize * 2).toBeLessThanOrEqual(880);

    // App.svelte drives 3-column proportional flex sizing so 900px window never clips the right column
    expect(appSvelte).toContain('--sidebar-ratio');
    expect(appSvelte).toContain('--middle-ratio');
    expect(appSvelte).toContain('--right-ratio');
    expect(appSvelte).toContain('flex: var(--sidebar-ratio) 1 0%');
    expect(appSvelte).toContain('flex: var(--middle-ratio) 1 0%');
    expect(appSvelte).toContain('flex: var(--right-ratio) 1 0%');
    expect(appSvelte).not.toContain('width: var(--sidebar-width)');
    expect(appSvelte).not.toContain('width: var(--right-panel-width)');
    expect(appSvelte).not.toContain('width: 220px');
    expect(appSvelte).not.toContain('width: 38%');

    // No hardcoded px or em font sizes / spacings remaining inside App.svelte <style>
    const styleMatch = /<style[^>]*>([\s\S]*?)<\/style>/i.exec(appSvelte);
    expect(styleMatch).not.toBeNull();
    const styleBody = styleMatch![1].replace(/\/\*[\s\S]*?\*\//g, '');
    expect(styleBody).not.toMatch(/\b\d+(?:\.\d+)?(?:px|em)\b/);

    // Copy & contextmenu whitelist narrowed: bootstrap card & error banner must not opt in
    expect(appSvelte).not.toContain('selectable-text');
    expect(appSvelte).not.toContain('data-allow-contextmenu');

    // Unimplemented shell actions must NOT register fake handlers or intercept Cmd/Ctrl+W
    for (const forbiddenHandler of [
      'file.close_window',
      'window.minimize',
      'app.quit',
      'edit.cut',
      'edit.paste',
      'edit.select_all',
      'edit.copy',
    ]) {
      expect(appSvelte).not.toContain(`registerHandler('${forbiddenHandler}'`);
    }
    expect(appSvelte).not.toContain("dispatchAction(\n            'file.close_window'");
    expect(appSvelte).not.toContain("dispatchAction('file.close_window'");
    const actionsStoreTs = fs.readFileSync(
      path.join(REPO_ROOT, 'src/stores/actions.svelte.ts'),
      'utf8',
    );
    expect(appSvelte).toContain('registerProductionShellActions(');
    expect(actionsStoreTs).toContain("bind('view.working_copy'");
    expect(actionsStoreTs).toContain("bind('app.about'");
    expect(actionsStoreTs).toContain("bind('help.documentation'");
  });

  it('enforces desktop contextmenu policy via main.ts shouldAllowContextMenu', () => {
    const makeElement = (elementTokens: readonly string[]) => ({
      closest: (selector: string) => {
        const selectors = selector.split(',').map((item) => item.trim());
        const matched = selectors.some((allowedSelector) =>
          elementTokens.includes(allowedSelector),
        );
        return matched ? { matched: true } : null;
      },
    });

    expect(shouldAllowContextMenu(null)).toBe(false);
    expect(shouldAllowContextMenu(undefined)).toBe(false);
    expect(shouldAllowContextMenu(makeElement(['.bootstrap-card', 'dd']))).toBe(false);
    expect(shouldAllowContextMenu(makeElement(['.error-banner', 'p']))).toBe(false);
    expect(shouldAllowContextMenu(makeElement(['.sidebar-column', 'aside']))).toBe(false);
    expect(shouldAllowContextMenu(makeElement(['[data-allow-contextmenu]']))).toBe(false);
    expect(shouldAllowContextMenu(makeElement(['[data-allow-contextmenu="false"]']))).toBe(false);

    expect(shouldAllowContextMenu(makeElement(['input']))).toBe(true);
    expect(shouldAllowContextMenu(makeElement(['textarea']))).toBe(true);
    expect(shouldAllowContextMenu(makeElement(['[contenteditable="true"]']))).toBe(true);
    expect(shouldAllowContextMenu(makeElement(['.diff-content']))).toBe(true);
    expect(shouldAllowContextMenu(makeElement(['.commit-details-selectable']))).toBe(true);
    expect(
      shouldAllowContextMenu({
        parentElement: makeElement(['.diff-content']),
      }),
    ).toBe(true);
  });

  describe.each([
    {
      platformName: 'macOS' as const,
      navigatorPlatform: 'MacIntel',
      navigatorUserAgent: 'Mozilla/5.0 (Macintosh; Intel Mac OS X 14_0)',
      metaKey: true,
      ctrlKey: false,
    },
    {
      platformName: 'Windows' as const,
      navigatorPlatform: 'Win32',
      navigatorUserAgent: 'Mozilla/5.0 (Windows NT 10.0; Win64; x64)',
      metaKey: false,
      ctrlKey: true,
    },
  ])('10P Shell Actions & Keybindings ($platformName)', (platformCase) => {
    afterEach(() => {
      vi.unstubAllGlobals();
    });

    it('wires 10P view & shell actions with exclusive selection, native edit yielding, and non-interception of Cmd/Ctrl+W', async () => {
      vi.stubGlobal('navigator', {
        platform: platformCase.navigatorPlatform,
        userAgent: platformCase.navigatorUserAgent,
      });

      const repo = createRepoStore();
      const actions = createActionsStore();

      await repo.bootstrapApp();
      expect(repo.isNonTauriFallback).toBe(true);
      expect(repo.lastError).toBeNull();

      let viewSwitchedCount = 0;
      const unregisterView = actions.registerHandler('view.working_copy', () => {
        viewSwitchedCount += 1;
      });

      const res1 = await actions.dispatchAction('view.working_copy');
      const res2 = await actions.dispatchAction('view.working_copy');
      expect(res1.executed).toBe(true);
      expect(res2.executed).toBe(true);
      expect(viewSwitchedCount).toBe(2);
      expect(actions.isChecked('view.working_copy')).toBe(true);

      // Cmd+1 / Ctrl+1 triggers view.working_copy with preventDefault
      let viewPrevented = false;
      const keyViewRes = await actions.handleKeyDown(
        createMockKeyboardEvent({
          key: '1',
          code: 'Digit1',
          metaKey: platformCase.metaKey,
          ctrlKey: platformCase.ctrlKey,
          preventDefault() {
            viewPrevented = true;
          },
        }),
        { focusScope: 'working_copy', isTextInputFocused: false },
      );
      expect(viewPrevented).toBe(true);
      expect(keyViewRes).toEqual({ actionId: 'view.working_copy', executed: true });
      expect(viewSwitchedCount).toBe(3);

      // Cmd+W / Ctrl+W must not call preventDefault or report executed: true when no handler exists
      let closePrevented = false;
      const closeRes = await actions.handleKeyDown(
        createMockKeyboardEvent({
          key: 'w',
          code: 'KeyW',
          metaKey: platformCase.metaKey,
          ctrlKey: platformCase.ctrlKey,
          preventDefault() {
            closePrevented = true;
          },
        }),
        { focusScope: 'global', isTextInputFocused: false },
      );
      expect(closePrevented).toBe(false);
      expect(closeRes).toEqual({
        actionId: 'file.close_window',
        executed: false,
        reason: 'no_handler',
      });
      expect(closeRes?.executed).toBe(false);

      // edit.undo yields while typing in composer input without calling preventDefault
      let undoPrevented = false;
      const undoRes = await actions.handleKeyDown(
        createMockKeyboardEvent({
          key: 'z',
          code: 'KeyZ',
          metaKey: platformCase.metaKey,
          ctrlKey: platformCase.ctrlKey,
          altKey: false,
          shiftKey: false,
          preventDefault() {
            undoPrevented = true;
          },
        }),
        { focusScope: 'composer', isTextInputFocused: true, hasRepo: true },
      );
      expect(undoPrevented).toBe(false);
      expect(undoRes).toEqual({
        actionId: 'edit.undo',
        executed: false,
        reason: 'yielded_to_text_input',
      });

      unregisterView();
    });
  });
});
