// 动作在途互斥判定辅助

import { MUTUALLY_EXCLUSIVE_WRITE_ACTION_IDS } from './constants';
import type { InFlightActionSnapshot, InternalInFlightEntry } from './types';

/** 判断指定动作是否已有在途记录命中目标路径 */
export function isActionInFlightInEntries(
  entries: readonly InternalInFlightEntry[],
  actionId: string,
  targetPath?: string,
): boolean {
  for (const entry of entries) {
    if (entry.actionId !== actionId) {
      continue;
    }
    if (targetPath === undefined || entry.paths.includes(targetPath)) {
      return true;
    }
  }
  return false;
}

/** 判断指定动作与目标路径是否被同仓在途写动作互斥阻断 */
export function isActionBlockedByInFlight(
  entries: readonly InternalInFlightEntry[],
  actionId: string,
  targetPaths: readonly string[],
): boolean {
  if (entries.length === 0) {
    return false;
  }

  const isWriteAction = MUTUALLY_EXCLUSIVE_WRITE_ACTION_IDS.has(actionId);
  for (const entry of entries) {
    if (entry.actionId === actionId) {
      return true;
    }
    if (isWriteAction && MUTUALLY_EXCLUSIVE_WRITE_ACTION_IDS.has(entry.actionId)) {
      return true;
    }
    if (
      targetPaths.length > 0 &&
      entry.paths.length > 0 &&
      entry.paths.some((inFlightPath) => targetPaths.includes(inFlightPath))
    ) {
      return true;
    }
  }
  return false;
}

export type { InFlightActionSnapshot };
