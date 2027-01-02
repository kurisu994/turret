// 轻量 Svelte 5 响应式读取观察辅助：用于在异步操作窗口（如建通道期间）持续感知响应式状态中间漂移。
/**
 * 在独立 `$effect.root` 中通过 `$effect.pre` 持续订阅响应式 getter 的每次变化：
 * - 创建时立即执行一次读取并建立响应式依赖；
 * - 若 getter 依赖 Svelte 5 `$state` / `$derived`，每次变更都会第一时间触发 `onValue`；
 * - 若 getter 为普通非响应式函数，仅安全执行初始读取并在调用返回函数后释放。
 */
export function observeReactiveGetter<T>(
  getter: () => T,
  onValue: (value: T) => void,
): () => void {
  return $effect.root(() => {
    $effect.pre(() => {
      onValue(getter());
    });
  });
}
