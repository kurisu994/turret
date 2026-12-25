// 设置模块内部对象形状守卫

/** 判断未知值是否为非数组普通记录 */
export function isPlainRecord(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === 'object' && !Array.isArray(value);
}
