// 生产 TS 模块真实模块表：仅允许解析 src/app 与 src/components 下的 *.ts 源码模块
// （例如从 App.svelte 静态导入的领域模块及 .svelte.ts Runes 模块），
// 供 tests/ui/a-shared.ts 的自定义渲染器在 Node 宿主中按编译产物相对路径还原真实依赖。
// shiki.worker 保持由 a-shared.ts 原有的独立模块变量提供，不在此重复加载。
const rawSourceModules = import.meta.glob<object>(
  ['/src/app/**/*.ts', '/src/components/**/*.ts', '!**/shiki.worker.ts'],
  { eager: true, import: '*' },
);

/** 将 Vite glob 键归一化为仓库根相对路径（无前导斜杠），并严格限定在允许的源码目录内 */
function normalizeSourceModuleKey(rawKey: string): string | null {
  const posixKey = rawKey.split('\\').join('/');
  const marker = '/src/';
  const markerIndex = posixKey.indexOf(marker);
  const normalized =
    markerIndex >= 0 ? posixKey.slice(markerIndex + 1) : posixKey.replace(/^\.?\//, '');
  if (!normalized.startsWith('src/app/') && !normalized.startsWith('src/components/')) {
    return null;
  }
  if (!normalized.endsWith('.ts')) {
    return null;
  }
  return normalized;
}

const normalizedModules: Record<string, object> = {};
for (const [rawKey, moduleNamespace] of Object.entries(rawSourceModules)) {
  const normalizedKey = normalizeSourceModuleKey(rawKey);
  if (normalizedKey !== null) {
    normalizedModules[normalizedKey] = moduleNamespace;
  }
}

/** 仓库根相对路径到真实 TS 模块命名空间（含 .svelte.ts 源码键）的只读映射 */
export const PRODUCTION_SOURCE_TS_MODULES: Readonly<Record<string, object>> =
  normalizedModules;
