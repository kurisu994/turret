// 草稿 Store 基础数值、OID 归一化与全局唯一身份序列工具

/** 判定未知值是否为有限数字 */
export function isFiniteNumber(value: unknown): value is number {
  return typeof value === 'number' && Number.isFinite(value);
}

/** 将 OID 文本归一化为小写去空白字符串，空值返回 null */
export function normalizeOid(oid: string | null | undefined): string | null {
  if (typeof oid !== 'string') {
    return null;
  }
  const trimmed = oid.trim().toLowerCase();
  return trimmed.length > 0 ? trimmed : null;
}

// 模块级单调序列：确保跨 store、跨窗口、同仓并发签发的身份全局唯一（P1-16）
let globalStoreInstanceSeq = 0;
let globalAiRequestSeq = 0;
let globalCommitOpSeq = 0;

/** 生成短随机熵文本（优先 crypto.randomUUID） */
export function generateUniqueEntropy(): string {
  if (
    typeof globalThis !== 'undefined' &&
    typeof globalThis.crypto !== 'undefined' &&
    typeof globalThis.crypto.randomUUID === 'function'
  ) {
    return globalThis.crypto.randomUUID().replace(/-/g, '').slice(0, 12);
  }
  const timePart = Date.now().toString(36);
  const randPart = Math.floor(Math.random() * 0xffffffff)
    .toString(36)
    .padStart(7, '0');
  return `${timePart}${randPart}`;
}

/** 分配下一个全局唯一的 Store 实例序列号 */
export function allocateStoreInstanceSeq(): number {
  globalStoreInstanceSeq += 1;
  return globalStoreInstanceSeq;
}

/** 分配下一个全局唯一的 AI 请求序列号 */
export function allocateAiRequestSeq(): number {
  globalAiRequestSeq += 1;
  return globalAiRequestSeq;
}

/** 分配下一个全局唯一的提交操作序列号 */
export function allocateCommitOpSeq(): number {
  globalCommitOpSeq += 1;
  return globalCommitOpSeq;
}

/** 向有界集合写入元素并按 FIFO 淘汰最旧非保护项 */
export function addBoundedSetEntry(
  set: Set<string>,
  value: string,
  maxSize: number,
  protectedValue?: string | null,
): void {
  if (set.has(value)) {
    return;
  }
  while (set.size >= maxSize) {
    let evicted = false;
    for (const oldest of set) {
      if (oldest === protectedValue) {
        continue;
      }
      set.delete(oldest);
      evicted = true;
      break;
    }
    if (!evicted) {
      break;
    }
  }
  set.add(value);
}

/** 向有界 Map 写入条目并按 FIFO 淘汰最旧非保护键 */
export function setBoundedMapEntry<V>(
  map: Map<string, V>,
  key: string,
  value: V,
  maxSize: number,
  protectedKey?: string | null,
): void {
  if (map.has(key)) {
    map.delete(key);
  }
  while (map.size >= maxSize) {
    let evicted = false;
    for (const oldestKey of map.keys()) {
      if (oldestKey === protectedKey) {
        continue;
      }
      map.delete(oldestKey);
      evicted = true;
      break;
    }
    if (!evicted) {
      break;
    }
  }
  map.set(key, value);
}
