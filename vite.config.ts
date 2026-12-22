import { defineConfig } from 'vitest/config';
import { svelte } from '@sveltejs/vite-plugin-svelte';
import { compileModule } from 'svelte/compiler';
import { transformWithEsbuild } from 'vite';
import tailwindcss from '@tailwindcss/vite';
import { fileURLToPath } from 'node:url';

// Vite 与 Vitest 共享构建及测试配置（ESM）
export default defineConfig({
  plugins: [
    tailwindcss(),
    ...(process.env.VITEST
      ? [
          ...svelte().filter((plugin) => plugin.name !== 'vite-plugin-svelte-module'),
          {
            name: 'vitest-svelte-client-runes',
            enforce: 'post' as const,
            async transform(code: string, id: string) {
              const cleanId = id.split('?')[0];
              if (!cleanId.endsWith('.svelte.ts')) return null;
              const js = await transformWithEsbuild(code, cleanId, {
                loader: 'ts',
                target: 'esnext',
              });
              const compiled = compileModule(js.code, {
                filename: cleanId,
                generate: 'client',
                dev: false,
              });
              return { code: compiled.js.code, map: compiled.js.map };
            },
          },
        ]
      : [svelte()]),
  ],
  clearScreen: false,
  // Shiki Worker 按需动态加载语言与主题会产生代码分割，必须使用 ES Module Worker 格式
  worker: {
    format: 'es',
  },
  server: {
    port: 1420,
    strictPort: true,
    watch: {
      ignored: ['**/src-tauri/**'],
    },
  },
  envPrefix: ['VITE_', 'TAURI_ENV_*'],
  resolve: {
    alias: {
      $lib: fileURLToPath(new URL('./src/lib', import.meta.url)),
      $stores: fileURLToPath(new URL('./src/stores', import.meta.url)),
      ...(process.env.VITEST
        ? {
            'svelte/renderer': fileURLToPath(
              new URL('./node_modules/svelte/src/renderer/index.js', import.meta.url),
            ),
          }
        : {}),
    },
    // Vitest Node 环境下启用 browser 条件以正确加载 Svelte 5 Runes (.svelte.ts)
    conditions: process.env.VITEST ? ['browser'] : undefined,
  },
  test: {
    environment: 'node',
    server: {
      deps: {
        inline: [/^svelte\/renderer$/],
      },
    },
    include: ['**/*.test.ts'],
    exclude: ['**/node_modules/**', '**/dist/**', '**/src-tauri/**'],
  },
});
