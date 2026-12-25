import type { NativeWindowBridge } from '$lib/ipc';
import type {
  ImagePreviewReleaser,
  ImagePreviewResolver,
} from './preview-types';

// 应用壳可选依赖注入属性与窗口标签探测（供生产入口与测试共用）。

  /** App.svelte 可选依赖注入属性（生产默认走 Tauri 运行时，测试环境可注入替身） */
  export interface AppProps {
    resolvePreview?: ImagePreviewResolver;
    releasePreview?: ImagePreviewReleaser;
    windowBridge?: NativeWindowBridge | null;
    /** 当前窗口标签（默认探测 Tauri 当前窗口标签或回退为 'main'） */
    windowLabel?: string;
  }

  /**
   * 探测当前桌面窗口标签（零越层导入 Tauri 原生 API，缺省安全回退 'main'，10F P0-07）。
   */
  export function resolveCurrentWindowLabel(override?: string): string {
    if (typeof override === 'string' && override.trim().length > 0) {
      return override.trim();
    }
    if (typeof window !== 'undefined') {
      const internals: unknown = Reflect.get(window, '__TAURI_INTERNALS__');
      if (internals !== null && typeof internals === 'object') {
        const metadata: unknown = Reflect.get(internals, 'metadata');
        if (metadata !== null && typeof metadata === 'object') {
          const currentWindow: unknown = Reflect.get(metadata, 'currentWindow');
          if (currentWindow !== null && typeof currentWindow === 'object') {
            const label: unknown = Reflect.get(currentWindow, 'label');
            if (typeof label === 'string' && label.trim().length > 0) {
              return label.trim();
            }
          }
        }
      }
    }
    return 'main';
  }
