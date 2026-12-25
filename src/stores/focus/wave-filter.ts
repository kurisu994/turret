// 焦点与侧边栏共享的交付波次筛选工具

import { CURRENT_DELIVERED_WAVES } from '$stores/actions.svelte';
import type { DeliveredWavesOption } from './types';

/** 将显式波次选项归一化为可查询集合，all 返回 null 表示全部开放 */
export function toWaveSet(
  option: DeliveredWavesOption | undefined,
  fallback: ReadonlySet<string>,
): ReadonlySet<string> | null {
  if (option === 'all') {
    return null;
  }
  if (option === 'current_baseline') {
    return CURRENT_DELIVERED_WAVES;
  }
  if (option === undefined) {
    return fallback;
  }
  return new Set<string>(option);
}
