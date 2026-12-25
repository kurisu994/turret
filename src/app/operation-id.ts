// 高熵操作 ID 生成器（C-R1-P1-08）。

  let fallbackUniqueOperationSeq = 0;

  /**
   * 生成全局唯一操作 ID（C-R1-P1-08）：
   * 优先使用 Web Crypto `crypto.randomUUID()`，杜绝多窗口同毫秒操作 ID 碰撞与跨窗提前取消误消费；
   * 仅在无 `randomUUID` 环境下使用高熵随机串与单调序号兜底。
   */
  export function generateUniqueOperationId(prefix: string): string {
    const cleanPrefix = prefix.trim().replace(/[^A-Za-z0-9_-]+/g, '-') || 'op';
    const uuid = globalThis.crypto?.randomUUID?.();
    if (typeof uuid === 'string' && uuid.length > 0) {
      return `op-${cleanPrefix}-${uuid}`;
    }
    fallbackUniqueOperationSeq += 1;
    const randA = Math.random().toString(36).slice(2, 10);
    const randB = Math.random().toString(36).slice(2, 10);
    return `op-${cleanPrefix}-${Date.now().toString(36)}-${fallbackUniqueOperationSeq.toString(36)}-${randA}${randB}`;
  }
