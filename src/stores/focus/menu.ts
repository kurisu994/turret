// 菜单项可用性计算辅助

import type { ActionDefinition, ActionRuntimeContext } from '$lib/actions';
import { evaluateActionEnablement, type ActionsStore } from '$stores/actions.svelte';
import { evaluateActionContextEligibility } from './keyboard';
import { matchesFocusScopeForMenu } from './scope-utils';
import type {
  ActionCapabilityContext,
  MenuActionAvailability,
  MenuActionDisableReason,
} from './types';

/** 计算单个动作菜单项的启用态、选中态与禁用原因 */
export function evaluateMenuItemAvailability(
  linkedActions: ActionsStore,
  action: ActionDefinition,
  ctx: ActionRuntimeContext,
  capabilities: ActionCapabilityContext | undefined,
  allowedWaves: ReadonlySet<string> | null,
  isUsingCustomWaves: boolean,
  enforceFocusScope: boolean,
): MenuActionAvailability {
    const hasHandler = linkedActions.hasHandler(action.id);
    const baselineEnabled = linkedActions.canExecute(action.id, ctx);
    const eligibility = evaluateActionContextEligibility(action, ctx, capabilities);

    let contextReason: MenuActionDisableReason | undefined;
    if (
      enforceFocusScope &&
      ctx.isTextInputFocused &&
      action.textInputPriority === 'disabled_in_text_input'
    ) {
      contextReason = 'disabled_in_text_input';
    } else if (enforceFocusScope && !matchesFocusScopeForMenu(action, ctx)) {
      contextReason = 'scope_mismatch';
    } else if (!eligibility.eligible) {
      contextReason = eligibility.reason;
    }

    const contextEnabled = contextReason === undefined;

    let reason: MenuActionDisableReason | undefined = contextReason;
    let enabled = contextEnabled;

    const waveImplemented =
      allowedWaves === null || allowedWaves.has(action.implementedInWave);

    if (!waveImplemented) {
      enabled = false;
      reason = 'not_implemented';
    } else if (!hasHandler) {
      enabled = false;
      if (reason === undefined) {
        reason = 'no_handler';
      }
    } else if (!isUsingCustomWaves && !baselineEnabled) {
      // 生产默认态严格以 actionsStore.canExecute 为底线，杜绝 enabled=true 与 canExecute=false 分裂
      enabled = false;
      if (reason === undefined) {
        reason = !evaluateActionEnablement(action, ctx) ? 'not_implemented' : 'no_handler';
      }
    }

    return {
      id: action.id,
      title: action.title,
      category: action.category,
      enabled,
      contextEnabled,
      baselineEnabled,
      hasHandler,
      checked: linkedActions.isChecked(action.id),
      checkable: action.checkable,
      macosMenuPath: action.macosMenuPath,
      windowsMenuPath: action.windowsMenuPath,
      macosShortcut: action.macosShortcut,
      windowsShortcut: action.windowsShortcut,
      implementedInWave: action.implementedInWave,
      reason: enabled ? undefined : reason,
    };
}
