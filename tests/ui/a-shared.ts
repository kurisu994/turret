// M1.0（a01–a16）UI 验收套件共用辅助模块（非 .test.ts 后缀，供 a.test.ts 与 a01–a16.test.ts 复用）

import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { inflateSync } from 'node:zlib';
import type * as SvelteRuntimeNamespace from 'svelte';
import type { Component, Snippet } from 'svelte';
import { compile } from 'svelte/compiler';
import { createRenderer, type NodeType } from 'svelte/renderer';
import * as TanstackVirtualModule from '@tanstack/svelte-virtual';
import * as actionsLibModule from '$lib/actions';
import {
  PRODUCTION_NATIVE_MENU_ACTION_IDS,
  normalizeShortcut,
  type ActionDefinition,
  type ActionRuntimeContext,
} from '$lib/actions';
import * as ipcLibModule from '$lib/ipc';
import type {
  AllowedActions,
  DiffBasis,
  DiffResponse,
  LayoutSnapshot,
  RepoSnapshot,
} from '$lib/ipc';
import * as actionsStoreModule from '$stores/actions.svelte';
import {
  PRODUCTION_DELIVERED_WAVES,
  createActionsStore,
  createStandaloneProductionShellState,
  registerProductionShellActions,
  type ActionsStore,
  type ProductionShellActionEffects,
} from '$stores/actions.svelte';
import * as draftStoreModule from '$stores/draft.svelte';
import * as focusStoreModule from '$stores/focus.svelte';
import * as layoutStoreModule from '$stores/layout.svelte';
import * as repoStoreModule from '$stores/repo.svelte';
import * as settingsStoreModule from '$stores/settings.svelte';
import * as shikiWorkerModule from '../../src/components/diff-viewer/shiki.worker';
import * as AppModule from '../../src/App.svelte';
import * as SidebarModule from '../../src/components/sidebar/Sidebar.svelte';
import * as ToolbarModule from '../../src/components/toolbar/Toolbar.svelte';
import * as ActivityModule from '../../src/components/toolbar/Activity.svelte';
import * as WorkingCopySplitModule from '../../src/components/working-copy/WorkingCopySplit.svelte';
import * as StatusBannerModule from '../../src/components/working-copy/StatusBanner.svelte';
import * as AiControlsModule from '../../src/components/working-copy/AiControls.svelte';
import * as ComposerModule from '../../src/components/working-copy/Composer.svelte';
import * as FileListModule from '../../src/components/working-copy/FileList.svelte';
import * as DiffViewerModule from '../../src/components/diff-viewer/DiffViewer.svelte';
import * as UnifiedDiffModule from '../../src/components/diff-viewer/UnifiedDiff.svelte';
import * as ImageDiffModule from '../../src/components/diff-viewer/ImageDiff.svelte';
import * as MetadataDiffModule from '../../src/components/diff-viewer/MetadataDiff.svelte';
import * as AiSettingsModule from '../../src/components/settings/AiSettings.svelte';
import * as GeneralSettingsModule from '../../src/components/settings/GeneralSettings.svelte';

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);

/** 仓库根目录绝对路径 */
export const REPO_ROOT = path.resolve(__dirname, '../..');

const svelteClientUrl = pathToFileURL(
  fs.realpathSync(path.resolve(__dirname, '../../node_modules/svelte/src/index-client.js')),
).href;

/** Svelte 5 客户端运行时（用于在 Vitest Node 环境挂载真实生产 Svelte 组件，realpath 复用同一响应式图） */
export const svelteClientRuntime: typeof SvelteRuntimeNamespace = await import(svelteClientUrl);
export const { flushSync, mount, unmount } = svelteClientRuntime;

/**
 * 以兼容 tsc --noEmit（declare module '*.svelte' 仅含 default）与 svelte-check 的方式读取 .svelte 模块导出
 */
export function readModuleExport<T>(mod: object, exportName: string): T {
  if (!(exportName in mod)) {
    throw new Error(`Expected module export "${exportName}" to exist`);
  }
  const candidate: unknown = Reflect.get(mod, exportName);
  const widened: unknown = candidate;
  return widened as T;
}

interface SsrRendererLike {
  push: (chunk: string) => void;
}

/** 构造与 Svelte 5 svelte/server 兼容的零参测试 Snippet */
export function createSsrSnippet(html: string): Snippet {
  const fn: unknown = (renderer: SsrRendererLike) => {
    renderer.push(html);
  };
  return fn as Snippet;
}

/** 刷新多轮微任务队列，等待异步 IPC / Promise / Svelte $effect 全部落定 */
export async function flushMicrotasks(rounds = 10): Promise<void> {
  for (let i = 0; i < rounds; i += 1) {
    await Promise.resolve();
  }
}

// ── 真实可解码六格式图片二进制生成器与完整结构解码校验器（10F P0-10，绝非仅查魔数） ──

function crc32Bytes(data: Uint8Array): number {
  let crc = 0xffffffff;
  for (let i = 0; i < data.length; i += 1) {
    crc ^= data[i];
    for (let bit = 0; bit < 8; bit += 1) {
      crc = (crc & 1) !== 0 ? (crc >>> 1) ^ 0xedb88320 : crc >>> 1;
    }
  }
  return (crc ^ 0xffffffff) >>> 0;
}

function adler32Bytes(data: Uint8Array): number {
  const MOD = 65521;
  let s1 = 1;
  let s2 = 0;
  for (let i = 0; i < data.length; i += 1) {
    s1 = (s1 + data[i]) % MOD;
    s2 = (s2 + s1) % MOD;
  }
  return ((s2 << 16) | s1) >>> 0;
}

function writeU32BE(buf: number[], value: number): void {
  buf.push((value >>> 24) & 0xff, (value >>> 16) & 0xff, (value >>> 8) & 0xff, value & 0xff);
}

function writeU32LE(buf: number[], value: number): void {
  buf.push(value & 0xff, (value >>> 8) & 0xff, (value >>> 16) & 0xff, (value >>> 24) & 0xff);
}

function writeU16BE(buf: number[], value: number): void {
  buf.push((value >>> 8) & 0xff, value & 0xff);
}

function writeU16LE(buf: number[], value: number): void {
  buf.push(value & 0xff, (value >>> 8) & 0xff);
}

function readU32BE(bytes: Uint8Array, offset: number): number {
  return (
    ((bytes[offset] << 24) |
      (bytes[offset + 1] << 16) |
      (bytes[offset + 2] << 8) |
      bytes[offset + 3]) >>>
    0
  );
}

function readU32LE(bytes: Uint8Array, offset: number): number {
  return (
    (bytes[offset] |
      (bytes[offset + 1] << 8) |
      (bytes[offset + 2] << 16) |
      (bytes[offset + 3] << 24)) >>>
    0
  );
}

function readU16BE(bytes: Uint8Array, offset: number): number {
  return ((bytes[offset] << 8) | bytes[offset + 1]) >>> 0;
}

function readU16LE(bytes: Uint8Array, offset: number): number {
  return (bytes[offset] | (bytes[offset + 1] << 8)) >>> 0;
}

function readI32LE(bytes: Uint8Array, offset: number): number {
  return (
    bytes[offset] |
    (bytes[offset + 1] << 8) |
    (bytes[offset + 2] << 16) |
    (bytes[offset + 3] << 24)
  );
}

function pushPngChunk(out: number[], type: string, data: Uint8Array): void {
  writeU32BE(out, data.length);
  const typeBytes = new Uint8Array([
    type.charCodeAt(0),
    type.charCodeAt(1),
    type.charCodeAt(2),
    type.charCodeAt(3),
  ]);
  for (const b of typeBytes) {
    out.push(b);
  }
  for (const b of data) {
    out.push(b);
  }
  const crcInput = new Uint8Array(4 + data.length);
  crcInput.set(typeBytes, 0);
  crcInput.set(data, 4);
  writeU32BE(out, crc32Bytes(crcInput));
}

/** 生成完整有效可解码的 RGBA PNG 二进制样本（含合法 IHDR、zlib 压缩 IDAT 与 IEND） */
export function makeValidPng(
  width: number,
  height: number,
  rgba: readonly [number, number, number, number],
): Uint8Array {
  const out: number[] = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];
  const ihdr: number[] = [];
  writeU32BE(ihdr, width);
  writeU32BE(ihdr, height);
  ihdr.push(8, 6, 0, 0, 0);
  pushPngChunk(out, 'IHDR', new Uint8Array(ihdr));

  const rowBytes = 1 + width * 4;
  const raw = new Uint8Array(height * rowBytes);
  for (let y = 0; y < height; y += 1) {
    const rowStart = y * rowBytes;
    raw[rowStart] = 0x00;
    for (let x = 0; x < width; x += 1) {
      const px = rowStart + 1 + x * 4;
      raw[px] = rgba[0];
      raw[px + 1] = rgba[1];
      raw[px + 2] = rgba[2];
      raw[px + 3] = rgba[3];
    }
  }
  const zlib: number[] = [0x78, 0x01];
  let offset = 0;
  while (offset < raw.length || offset === 0) {
    const blockLen = Math.min(raw.length - offset, 0xffff);
    const isFinal = offset + blockLen === raw.length;
    zlib.push(isFinal ? 0x01 : 0x00);
    writeU16LE(zlib, blockLen);
    writeU16LE(zlib, ~blockLen & 0xffff);
    for (let i = 0; i < blockLen; i += 1) {
      zlib.push(raw[offset + i]);
    }
    offset += blockLen;
    if (raw.length === 0) {
      break;
    }
  }
  writeU32BE(zlib, adler32Bytes(raw));
  pushPngChunk(out, 'IDAT', new Uint8Array(zlib));
  pushPngChunk(out, 'IEND', new Uint8Array(0));
  return new Uint8Array(out);
}

/** 构造仅包含 8 字节 PNG 签名 + 25 字节 IHDR 块的 33 字节截断 PNG 样本（缺失 IDAT 与 IEND，必须被真解码拒绝） */
export function makeTruncatedPngHeaderOnly(width: number, height: number): Uint8Array {
  const out: number[] = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];
  const ihdr: number[] = [];
  writeU32BE(ihdr, width);
  writeU32BE(ihdr, height);
  ihdr.push(8, 6, 0, 0, 0);
  pushPngChunk(out, 'IHDR', new Uint8Array(ihdr));
  return new Uint8Array(out);
}

/** 生成完整有效可解码的基线 JPEG 二进制样本（含 SOI/APP0/DQT/SOF0/DHT/SOS/熵编码与 EOI） */
export function makeValidBaselineJpeg(width: number, height: number, quantValue = 1): Uint8Array {
  const out: number[] = [
    0xff, 0xd8, 0xff, 0xe0, 0x00, 0x10, 0x4a, 0x46, 0x49, 0x46, 0x00, 0x01, 0x01, 0x00, 0x00,
    0x01, 0x00, 0x01, 0x00, 0x00, 0xff, 0xdb, 0x00, 0x43, 0x00,
  ];
  for (let i = 0; i < 64; i += 1) {
    out.push(quantValue & 0xff);
  }
  out.push(0xff, 0xc0, 0x00, 0x0b, 0x08);
  writeU16BE(out, height);
  writeU16BE(out, width);
  out.push(0x01, 0x01, 0x11, 0x00);
  for (const tableId of [0x00, 0x10]) {
    out.push(
      0xff, 0xc4, 0x00, 0x15, tableId, 0x00, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
      0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01,
    );
  }
  out.push(0xff, 0xda, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x3f, 0x00);
  const mcuCount = Math.ceil(width / 8) * Math.ceil(height / 8);
  let acc = 0;
  let bits = 0;
  const writeBits = (val: number, count: number): void => {
    for (let s = count - 1; s >= 0; s -= 1) {
      acc = ((acc << 1) | ((val >>> s) & 1)) & 0xff;
      bits += 1;
      if (bits === 8) {
        out.push(acc);
        if (acc === 0xff) {
          out.push(0x00);
        }
        acc = 0;
        bits = 0;
      }
    }
  };
  for (let i = 0; i < mcuCount; i += 1) {
    writeBits(0b00, 2);
    writeBits(0b00, 2);
  }
  if (bits > 0) {
    const pad = 8 - bits;
    const padded = ((acc << pad) | ((1 << pad) - 1)) & 0xff;
    out.push(padded);
    if (padded === 0xff) {
      out.push(0x00);
    }
  }
  out.push(0xff, 0xd9);
  return new Uint8Array(out);
}

/** 生成完整有效可解码的无损 VP8L WebP 二进制样本 */
export function makeValidVp8lWebp(width: number, height: number, green0: number): Uint8Array {
  const wm1 = width - 1;
  const hm1 = height - 1;
  const vp8x = new Uint8Array([
    0x10, 0x00, 0x00, 0x00, wm1 & 0xff, (wm1 >>> 8) & 0xff, (wm1 >>> 16) & 0xff, hm1 & 0xff,
    (hm1 >>> 8) & 0xff, (hm1 >>> 16) & 0xff,
  ]);
  const vp8l: number[] = [0x2f];
  writeU32LE(vp8l, ((wm1 & 0x3fff) | ((hm1 & 0x3fff) << 14) | (1 << 28)) >>> 0);
  let acc = 0;
  let bits = 0;
  const writeLsbBits = (val: number, count: number): void => {
    for (let i = 0; i < count; i += 1) {
      acc |= ((val >>> i) & 1) << bits;
      bits += 1;
      if (bits === 8) {
        vp8l.push(acc);
        acc = 0;
        bits = 0;
      }
    }
  };
  writeLsbBits(0, 1);
  writeLsbBits(0, 1);
  writeLsbBits(0, 1);
  writeLsbBits(1, 1);
  writeLsbBits(1, 1);
  writeLsbBits(1, 1);
  writeLsbBits(green0 & 0xff, 8);
  writeLsbBits((green0 ^ 0x11) & 0xff, 8);
  for (const sym of [0x40, 0xc0, 0xff]) {
    writeLsbBits(1, 1);
    writeLsbBits(0, 1);
    writeLsbBits(1, 1);
    writeLsbBits(sym, 8);
  }
  writeLsbBits(1, 1);
  writeLsbBits(0, 1);
  writeLsbBits(0, 1);
  writeLsbBits(0, 1);
  for (let y = 0; y < height; y += 1) {
    for (let x = 0; x < width; x += 1) {
      writeLsbBits((x ^ y) & 1, 1);
    }
  }
  if (bits > 0) {
    vp8l.push(acc);
  }
  const vp8lLen = vp8l.length;
  const vp8lPad = vp8lLen % 2 === 1 ? 1 : 0;
  const riffSize = 4 + (8 + vp8x.length) + (8 + vp8lLen + vp8lPad);
  const out: number[] = [0x52, 0x49, 0x46, 0x46];
  writeU32LE(out, riffSize);
  out.push(0x57, 0x45, 0x42, 0x50, 0x56, 0x50, 0x38, 0x58);
  writeU32LE(out, vp8x.length);
  for (const b of vp8x) {
    out.push(b);
  }
  out.push(0x56, 0x50, 0x38, 0x4c);
  writeU32LE(out, vp8lLen);
  for (const b of vp8l) {
    out.push(b);
  }
  if (vp8lPad === 1) {
    out.push(0x00);
  }
  return new Uint8Array(out);
}

/** 生成完整有效可解码的 GIF89a 二进制样本 */
export function makeValidGif(
  width: number,
  height: number,
  rgb0: readonly [number, number, number],
  rgb1: readonly [number, number, number],
): Uint8Array {
  const out: number[] = [0x47, 0x49, 0x46, 0x38, 0x39, 0x61];
  writeU16LE(out, width);
  writeU16LE(out, height);
  out.push(0x80, 0x00, 0x00, rgb0[0], rgb0[1], rgb0[2], rgb1[0], rgb1[1], rgb1[2], 0x2c);
  writeU16LE(out, 0);
  writeU16LE(out, 0);
  writeU16LE(out, width);
  writeU16LE(out, height);
  out.push(0x00, 0x02);
  const lzw: number[] = [];
  let acc = 0;
  let bits = 0;
  const writeLsb = (val: number, count: number): void => {
    for (let i = 0; i < count; i += 1) {
      acc |= ((val >>> i) & 1) << bits;
      bits += 1;
      if (bits === 8) {
        lzw.push(acc);
        acc = 0;
        bits = 0;
      }
    }
  };
  writeLsb(4, 3);
  let sinceClear = 0;
  for (let y = 0; y < height; y += 1) {
    for (let x = 0; x < width; x += 1) {
      writeLsb((x ^ y) & 1, 3);
      sinceClear += 1;
      if (sinceClear === 2) {
        writeLsb(4, 3);
        sinceClear = 0;
      }
    }
  }
  writeLsb(5, 3);
  if (bits > 0) {
    lzw.push(acc);
  }
  for (let off = 0; off < lzw.length; off += 255) {
    const chunk = lzw.slice(off, off + 255);
    out.push(chunk.length, ...chunk);
  }
  out.push(0x00, 0x3b);
  return new Uint8Array(out);
}

/** 生成完整有效可解码的 PNG-in-ICO 二进制样本 */
export function makeValidIco(
  entries: ReadonlyArray<readonly [number, number, readonly [number, number, number, number]]>,
): Uint8Array {
  const payloads = entries.map(([w, h, rgba]) => makeValidPng(w, h, rgba));
  const out: number[] = [0x00, 0x00, 0x01, 0x00];
  writeU16LE(out, entries.length);
  let offset = 6 + 16 * entries.length;
  for (let i = 0; i < entries.length; i += 1) {
    const [w, h] = entries[i];
    const len = payloads[i].length;
    out.push(w & 0xff, h & 0xff, 0, 0, 1, 0, 32, 0);
    writeU32LE(out, len);
    writeU32LE(out, offset);
    offset += len;
  }
  for (const payload of payloads) {
    for (const b of payload) {
      out.push(b);
    }
  }
  return new Uint8Array(out);
}

/** 生成合法安全的可渲染 SVG 字节样本 */
export function makeValidSvgBytes(
  width: number,
  height: number,
  tag: string,
  fillHex: string,
): Uint8Array {
  return new TextEncoder().encode(
    `<svg xmlns="http://www.w3.org/2000/svg" width="${width}" height="${height}" viewBox="0 0 ${width} ${height}" data-ver="${tag}"><rect width="${width}" height="${height}" fill="${fillHex}"/></svg>\n`,
  );
}

/** 生成完整有效可解码的 BMP-in-ICO（32bpp BGRA BITMAPINFOHEADER + XOR/AND 掩码）二进制样本 */
export function makeValidBmpIco(
  entries: ReadonlyArray<readonly [number, number, readonly [number, number, number, number]]>,
): Uint8Array {
  const payloads = entries.map(([w, h, rgba]) => {
    const xorStride = Math.floor((w * 32 + 31) / 32) * 4;
    const xorBytes = xorStride * h;
    const andStride = Math.floor((w + 31) / 32) * 4;
    const andBytes = andStride * h;
    const dib: number[] = [];
    // BITMAPINFOHEADER (40 bytes)
    writeU32LE(dib, 40); // biSize
    writeU32LE(dib, w >>> 0); // biWidth
    writeU32LE(dib, (h * 2) >>> 0); // biHeight = 2 * h (XOR + AND)
    writeU16LE(dib, 1); // biPlanes
    writeU16LE(dib, 32); // biBitCount
    writeU32LE(dib, 0); // biCompression = BI_RGB
    writeU32LE(dib, (xorBytes + andBytes) >>> 0); // biSizeImage
    writeU32LE(dib, 0); // biXPelsPerMeter
    writeU32LE(dib, 0); // biYPelsPerMeter
    writeU32LE(dib, 0); // biClrUsed
    writeU32LE(dib, 0); // biClrImportant
    // XOR pixel data (BGRA, bottom-up)
    for (let y = 0; y < h; y += 1) {
      for (let x = 0; x < w; x += 1) {
        dib.push(rgba[2], rgba[1], rgba[0], rgba[3]);
      }
    }
    // AND mask (all opaque = 0x00)
    for (let i = 0; i < andBytes; i += 1) {
      dib.push(0x00);
    }
    return new Uint8Array(dib);
  });

  const out: number[] = [0x00, 0x00, 0x01, 0x00];
  writeU16LE(out, entries.length);
  let offset = 6 + 16 * entries.length;
  for (let i = 0; i < entries.length; i += 1) {
    const [w, h] = entries[i];
    const len = payloads[i].length;
    out.push(w === 256 ? 0 : w & 0xff, h === 256 ? 0 : h & 0xff, 0, 0, 1, 0, 32, 0);
    writeU32LE(out, len);
    writeU32LE(out, offset);
    offset += len;
  }
  for (const payload of payloads) {
    for (const b of payload) {
      out.push(b);
    }
  }
  return new Uint8Array(out);
}

/** 构造缺失 IDAT（仅合法 IHDR + IEND）的 45 字节空壳 PNG 样本（10I R2 P0-13） */
export function makeEmptyShellPngNoIdat(width: number, height: number): Uint8Array {
  const out: number[] = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];
  const ihdr: number[] = [];
  writeU32BE(ihdr, width);
  writeU32BE(ihdr, height);
  ihdr.push(8, 6, 0, 0, 0);
  pushPngChunk(out, 'IHDR', new Uint8Array(ihdr));
  pushPngChunk(out, 'IEND', new Uint8Array(0));
  return new Uint8Array(out);
}

/** 构造保留合法 PNG 头、合法 CRC 与 IEND 文件尾但破坏 IDAT zlib 压缩像素数据的损坏 PNG 反例（10I R2 P0-13） */
export function makeCorruptedPngValidHeaderAndIend(width: number, height: number): Uint8Array {
  const out: number[] = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];
  const ihdr: number[] = [];
  writeU32BE(ihdr, width);
  writeU32BE(ihdr, height);
  ihdr.push(8, 6, 0, 0, 0);
  pushPngChunk(out, 'IHDR', new Uint8Array(ihdr));
  // 合法 chunk CRC32，但 zlib/deflate 压缩载荷损坏（非法 deflate block type=3 且校验和不匹配）
  const corruptedZlib = new Uint8Array([
    0x78, 0x01, 0x07, 0xff, 0xaa, 0x55, 0xde, 0xad, 0xbe, 0xef,
  ]);
  pushPngChunk(out, 'IDAT', corruptedZlib);
  pushPngChunk(out, 'IEND', new Uint8Array(0));
  return new Uint8Array(out);
}

/** 构造保留合法 PNG 头/IEND/CRC 与合法 zlib 流但破坏扫描线滤波字节（filter=9）的损坏 PNG 反例（10I R2 P0-13） */
export function makeCorruptedPngInvalidScanlineFilter(width: number, height: number): Uint8Array {
  const out: number[] = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];
  const ihdr: number[] = [];
  writeU32BE(ihdr, width);
  writeU32BE(ihdr, height);
  ihdr.push(8, 6, 0, 0, 0);
  pushPngChunk(out, 'IHDR', new Uint8Array(ihdr));

  const rowBytes = 1 + width * 4;
  const raw = new Uint8Array(height * rowBytes);
  raw[0] = 0x09; // 非法 PNG 扫描线滤波类型（合法值仅 0..4）
  const zlib: number[] = [0x78, 0x01, 0x01];
  writeU16LE(zlib, raw.length);
  writeU16LE(zlib, ~raw.length & 0xffff);
  for (let i = 0; i < raw.length; i += 1) {
    zlib.push(raw[i]);
  }
  writeU32BE(zlib, adler32Bytes(raw));
  pushPngChunk(out, 'IDAT', new Uint8Array(zlib));
  pushPngChunk(out, 'IEND', new Uint8Array(0));
  return new Uint8Array(out);
}

/** 构造保留合法 SOI/DQT/SOF0/DHT/SOS 与 EOI 文件尾但破坏 SOS 霍夫曼熵编码位流的损坏 JPEG 反例（10I R2 P0-13） */
export function makeCorruptedJpegValidHeadersAndEoi(width: number, height: number): Uint8Array {
  const valid = makeValidBaselineJpeg(width, height, 1);
  // 定位 SOS 段之后熵编码起始偏移，注入 2 字节（16 位）全未定义前缀码 0xCF 0xFE，保留合法头与末尾 EOI (0xFF 0xD9)
  let sosPos = -1;
  for (let i = 2; i + 4 <= valid.byteLength; i += 1) {
    if (valid[i] === 0xff && valid[i + 1] === 0xda) {
      sosPos = i;
      break;
    }
  }
  const entropyStart =
    sosPos >= 0 ? sosPos + 2 + readU16BE(valid, sosPos + 2) : valid.byteLength - 2;
  const mutated = new Uint8Array(valid.byteLength + 2);
  mutated.set(valid.subarray(0, entropyStart), 0);
  mutated[entropyStart] = 0xcf;
  mutated[entropyStart + 1] = 0xfe;
  mutated.set(valid.subarray(entropyStart), entropyStart + 2);
  return mutated;
}

/** 构造保留合法 GIF89a 头/GCT/Image Descriptor/minCodeSize/子块终结与 0x3B 文件尾但破坏 LZW 压缩像素数据的损坏 GIF 反例（10I R2 P0-13） */
export function makeCorruptedGifValidHeaderAndTrailer(width: number, height: number): Uint8Array {
  const out: number[] = [0x47, 0x49, 0x46, 0x38, 0x39, 0x61];
  writeU16LE(out, width);
  writeU16LE(out, height);
  out.push(0x80, 0x00, 0x00, 0x00, 0x00, 0x00, 0xff, 0xff, 0xff, 0x2c);
  writeU16LE(out, 0);
  writeU16LE(out, 0);
  writeU16LE(out, width);
  writeU16LE(out, height);
  // 合法 minCodeSize=2、合法 2 字节子块封装、0x00 子块终结与 0x3B Trailer，但 LZW 码字 0b111(7) 越界非法
  out.push(0x00, 0x02, 0x02, 0xff, 0xff, 0x00, 0x3b);
  return new Uint8Array(out);
}

/** 构造保留合法 RIFF/WEBP/VP8X 与 5 字节 VP8L 帧头但破坏无损压缩像素位流的损坏 WebP 反例（10I R2 P0-13） */
export function makeCorruptedWebpValidHeaderAndPayload(width: number, height: number): Uint8Array {
  const valid = makeValidVp8lWebp(width, height, 0x20);
  const mutated = new Uint8Array(valid);
  // RIFF(12) + VP8X(18) + VP8L chunk header(8) + VP8L 5-byte frame header(5) = 43 字节之后为压缩位流
  for (let i = 43; i < mutated.byteLength; i += 1) {
    mutated[i] = 0xff;
  }
  return mutated;
}

/** 构造保留合法 ICONDIR 与 40 字节 BMP 头但截断/破坏内嵌 BMP 像素数据的损坏 ICO 反例（10I R2 P0-13） */
export function makeCorruptedBmpIco(width: number, height: number): Uint8Array {
  const dib: number[] = [];
  writeU32LE(dib, 40);
  writeU32LE(dib, width >>> 0);
  writeU32LE(dib, (height * 2) >>> 0);
  writeU16LE(dib, 1);
  writeU16LE(dib, 32);
  writeU32LE(dib, 0);
  writeU32LE(dib, 0);
  writeU32LE(dib, 0);
  writeU32LE(dib, 0);
  writeU32LE(dib, 0);
  writeU32LE(dib, 0);
  // 仅写入 8 字节残缺像素载荷（远小于 width * height * 4 + AND 掩码所需字节）
  dib.push(0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88);

  const out: number[] = [0x00, 0x00, 0x01, 0x00, 0x01, 0x00];
  out.push(width === 256 ? 0 : width & 0xff, height === 256 ? 0 : height & 0xff, 0, 0, 1, 0, 32, 0);
  writeU32LE(out, dib.length);
  writeU32LE(out, 22);
  for (const b of dib) {
    out.push(b);
  }
  return new Uint8Array(out);
}

function isValidPngBitDepth(colorType: number, bitDepth: number): boolean {
  switch (colorType) {
    case 0:
      return bitDepth === 1 || bitDepth === 2 || bitDepth === 4 || bitDepth === 8 || bitDepth === 16;
    case 2:
    case 4:
    case 6:
      return bitDepth === 8 || bitDepth === 16;
    case 3:
      return bitDepth === 1 || bitDepth === 2 || bitDepth === 4 || bitDepth === 8;
    default:
      return false;
  }
}

function unfilterPngPass(
  inflated: Uint8Array,
  startOffset: number,
  passWidth: number,
  passHeight: number,
  bitsPerPixel: number,
): { nextOffset: number; decodedPixels: Uint8Array } {
  const bpp = Math.max(1, Math.ceil(bitsPerPixel / 8));
  const stride = Math.ceil((passWidth * bitsPerPixel) / 8);
  const rowBytes = 1 + stride;
  const requiredBytes = passHeight * rowBytes;
  if (startOffset + requiredBytes > inflated.byteLength) {
    throw new Error(
      `PNG decoded scanline length mismatch: expected at least ${startOffset + requiredBytes}, got ${inflated.byteLength}`,
    );
  }
  const decoded = new Uint8Array(passHeight * stride);
  for (let y = 0; y < passHeight; y += 1) {
    const srcRow = startOffset + y * rowBytes;
    const filterType = inflated[srcRow];
    if (filterType > 4) {
      throw new Error(`Invalid PNG scanline filter type ${filterType} at row ${y}`);
    }
    const dstRow = y * stride;
    const prevRow = (y - 1) * stride;
    for (let x = 0; x < stride; x += 1) {
      const rawByte = inflated[srcRow + 1 + x];
      const a = x >= bpp ? decoded[dstRow + x - bpp] : 0;
      const b = y > 0 ? decoded[prevRow + x] : 0;
      const c = x >= bpp && y > 0 ? decoded[prevRow + x - bpp] : 0;
      let recon = rawByte;
      if (filterType === 1) {
        recon = (rawByte + a) & 0xff;
      } else if (filterType === 2) {
        recon = (rawByte + b) & 0xff;
      } else if (filterType === 3) {
        recon = (rawByte + ((a + b) >>> 1)) & 0xff;
      } else if (filterType === 4) {
        const p = a + b - c;
        const pa = Math.abs(p - a);
        const pb = Math.abs(p - b);
        const pc = Math.abs(p - c);
        const pr = pa <= pb && pa <= pc ? a : pb <= pc ? b : c;
        recon = (rawByte + pr) & 0xff;
      }
      decoded[dstRow + x] = recon;
    }
  }
  return { nextOffset: startOffset + requiredBytes, decodedPixels: decoded };
}

class LsbBitStreamReader {
  private bitPos = 0;
  private readonly totalBits: number;

  constructor(
    private readonly data: Uint8Array,
    private readonly errorPrefix: string,
  ) {
    this.totalBits = data.byteLength * 8;
  }

  readBits(count: number): number {
    if (count === 0) {
      return 0;
    }
    if (this.bitPos + count > this.totalBits) {
      throw new Error(`Truncated ${this.errorPrefix} bitstream`);
    }
    let val = 0;
    for (let i = 0; i < count; i += 1) {
      const byteIdx = this.bitPos >>> 3;
      const bitIdx = this.bitPos & 7;
      val |= ((this.data[byteIdx] >>> bitIdx) & 1) << i;
      this.bitPos += 1;
    }
    return val >>> 0;
  }

  remainingBits(): number {
    return this.totalBits - this.bitPos;
  }
}

function buildCanonicalVp8lTree(codeLengths: readonly number[]): (reader: LsbBitStreamReader) => number {
  let maxLen = 0;
  let nonZeroCount = 0;
  let singleSym = -1;
  for (let sym = 0; sym < codeLengths.length; sym += 1) {
    const len = codeLengths[sym];
    if (len > 0) {
      nonZeroCount += 1;
      singleSym = sym;
      if (len > maxLen) {
        maxLen = len;
      }
    }
  }
  if (nonZeroCount === 0 || maxLen > 15) {
    throw new Error('Invalid WebP VP8L Huffman code lengths');
  }
  if (nonZeroCount === 1) {
    return () => singleSym;
  }

  const blCount = new Uint32Array(maxLen + 1);
  for (const len of codeLengths) {
    if (len > 0) {
      blCount[len] += 1;
    }
  }
  let kraft = 0;
  for (let len = 1; len <= maxLen; len += 1) {
    kraft = (kraft << 1) + blCount[len];
  }
  if (kraft !== 1 << maxLen) {
    throw new Error('Invalid WebP VP8L Huffman Kraft sum');
  }

  const nextCode = new Uint32Array(maxLen + 1);
  let code = 0;
  for (let bits = 1; bits <= maxLen; bits += 1) {
    code = (code + blCount[bits - 1]) << 1;
    nextCode[bits] = code;
  }

  const byLen = new Map<number, Map<number, number>>();
  for (let sym = 0; sym < codeLengths.length; sym += 1) {
    const len = codeLengths[sym];
    if (len === 0) {
      continue;
    }
    const canonicalCode = nextCode[len];
    nextCode[len] += 1;
    // VP8L 位流按 LSB-first 顺序写入反序码字
    let rev = 0;
    for (let i = 0; i < len; i += 1) {
      rev = (rev << 1) | ((canonicalCode >>> i) & 1);
    }
    let map = byLen.get(len);
    if (!map) {
      map = new Map<number, number>();
      byLen.set(len, map);
    }
    map.set(rev, sym);
  }

  return (reader: LsbBitStreamReader): number => {
    let acc = 0;
    for (let len = 1; len <= maxLen; len += 1) {
      acc |= reader.readBits(1) << (len - 1);
      const sym = byLen.get(len)?.get(acc);
      if (sym !== undefined) {
        return sym;
      }
    }
    throw new Error('Invalid WebP VP8L Huffman symbol in bitstream');
  };
}

function readVp8lPrefixCode(
  reader: LsbBitStreamReader,
  alphabetSize: number,
): (r: LsbBitStreamReader) => number {
  const isSimple = reader.readBits(1);
  if (isSimple === 1) {
    const numSymbols = reader.readBits(1) + 1;
    const isFirst8Bits = reader.readBits(1);
    const sym0 = reader.readBits(isFirst8Bits === 1 ? 8 : 1);
    if (sym0 >= alphabetSize) {
      throw new Error(`WebP VP8L simple prefix symbol ${sym0} out of range`);
    }
    if (numSymbols === 2) {
      const sym1 = reader.readBits(8);
      if (sym1 >= alphabetSize) {
        throw new Error(`WebP VP8L simple prefix symbol ${sym1} out of range`);
      }
      return (r) => (r.readBits(1) === 0 ? sym0 : sym1);
    }
    return () => sym0;
  }

  const codeLenOrder = [17, 18, 0, 1, 2, 3, 4, 5, 16, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];
  const numCodeLenCodes = reader.readBits(4) + 4;
  if (numCodeLenCodes > codeLenOrder.length) {
    throw new Error('Invalid WebP VP8L code-length table count');
  }
  const clLens = new Array<number>(19).fill(0);
  for (let i = 0; i < numCodeLenCodes; i += 1) {
    clLens[codeLenOrder[i]] = reader.readBits(3);
  }
  const decodeCl = buildCanonicalVp8lTree(clLens);

  let maxSymbol = alphabetSize;
  if (reader.readBits(1) === 1) {
    const lengthNBits = 2 + 2 * reader.readBits(3);
    maxSymbol = 2 + reader.readBits(lengthNBits);
    if (maxSymbol > alphabetSize) {
      throw new Error('WebP VP8L maxSymbol exceeds alphabet size');
    }
  }

  const symLens = new Array<number>(alphabetSize).fill(0);
  let prevNonZero = 8;
  let sym = 0;
  let symbolsLeft = maxSymbol;
  while (sym < alphabetSize && symbolsLeft > 0) {
    const code = decodeCl(reader);
    if (code < 16) {
      symLens[sym] = code;
      sym += 1;
      symbolsLeft -= 1;
      if (code !== 0) {
        prevNonZero = code;
      }
    } else if (code === 16) {
      const repeat = 3 + reader.readBits(2);
      if (sym + repeat > alphabetSize) {
        throw new Error('WebP VP8L code-length repeat overflow');
      }
      for (let k = 0; k < repeat; k += 1) {
        symLens[sym + k] = prevNonZero;
      }
      sym += repeat;
      symbolsLeft -= repeat;
    } else if (code === 17) {
      const repeat = 3 + reader.readBits(3);
      if (sym + repeat > alphabetSize) {
        throw new Error('WebP VP8L zero-length repeat overflow');
      }
      sym += repeat;
      symbolsLeft -= repeat;
    } else if (code === 18) {
      const repeat = 11 + reader.readBits(7);
      if (sym + repeat > alphabetSize) {
        throw new Error('WebP VP8L long zero-length repeat overflow');
      }
      sym += repeat;
      symbolsLeft -= repeat;
    } else {
      throw new Error(`Invalid WebP VP8L code-length symbol: ${code}`);
    }
  }
  return buildCanonicalVp8lTree(symLens);
}

function decodeVp8lPrefixValue(prefixCode: number, reader: LsbBitStreamReader): number {
  if (prefixCode < 4) {
    return prefixCode + 1;
  }
  const extraBits = (prefixCode - 2) >>> 1;
  const offset = (2 + (prefixCode & 1)) << extraBits;
  return offset + reader.readBits(extraBits) + 1;
}

const auditSvgSecurityWithProduction = readModuleExport<
  (rawSvg: string) => SvgSecurityValidationResult
>(ImageDiffModule, 'sanitizeOrValidateSvgPayload');

function decodeEmbeddedBmpIconEntry(
  entryBytes: Uint8Array,
  expectedWidth: number,
  expectedHeight: number,
): void {
  if (entryBytes.byteLength < 40) {
    throw new Error('Truncated ICO embedded BMP header');
  }
  const biSize = readU32LE(entryBytes, 0);
  if (biSize < 40 || biSize > entryBytes.byteLength) {
    throw new Error(`Invalid ICO embedded BMP header size: ${biSize}`);
  }
  const biWidth = readI32LE(entryBytes, 4);
  const biHeightRaw = readI32LE(entryBytes, 8);
  const biPlanes = readU16LE(entryBytes, 12);
  const biBitCount = readU16LE(entryBytes, 14);
  const biCompression = readU32LE(entryBytes, 16);
  const biSizeImage = readU32LE(entryBytes, 20);
  const biClrUsed = readU32LE(entryBytes, 32);

  if (biWidth !== expectedWidth) {
    throw new Error(
      `ICO embedded BMP width mismatch: expected ${expectedWidth}, got ${biWidth}`,
    );
  }
  // ICO 内嵌 BMP 高度为 XOR 位图 + AND 掩码总高度（2 * height）
  if (Math.abs(biHeightRaw) !== expectedHeight * 2) {
    throw new Error(
      `ICO embedded BMP height mismatch: expected ${expectedHeight * 2}, got ${Math.abs(biHeightRaw)}`,
    );
  }
  if (biPlanes !== 1) {
    throw new Error(`Invalid ICO embedded BMP planes: ${biPlanes}`);
  }
  if (
    biBitCount !== 1 &&
    biBitCount !== 4 &&
    biBitCount !== 8 &&
    biBitCount !== 16 &&
    biBitCount !== 24 &&
    biBitCount !== 32
  ) {
    throw new Error(`Unsupported ICO embedded BMP bit depth: ${biBitCount}`);
  }
  if (biCompression !== 0 && biCompression !== 3) {
    throw new Error(`Unsupported ICO embedded BMP compression: ${biCompression}`);
  }

  let paletteBytes = 0;
  if (biBitCount <= 8) {
    const paletteEntries = biClrUsed > 0 ? biClrUsed : 1 << biBitCount;
    paletteBytes = paletteEntries * 4;
  } else if (biCompression === 3) {
    paletteBytes = 12;
  }

  const xorStride = Math.floor((expectedWidth * biBitCount + 31) / 32) * 4;
  const xorBytes = xorStride * expectedHeight;
  const andStride = Math.floor((expectedWidth + 31) / 32) * 4;
  const andBytes = andStride * expectedHeight;
  const requiredMinBytes = biSize + paletteBytes + xorBytes + andBytes;
  if (requiredMinBytes > entryBytes.byteLength) {
    throw new Error(
      `Truncated ICO embedded BMP pixel payload: expected at least ${requiredMinBytes} bytes, got ${entryBytes.byteLength}`,
    );
  }
  if (biSizeImage > 0) {
    if (biSizeImage < xorBytes || biSize + paletteBytes + biSizeImage > entryBytes.byteLength) {
      throw new Error('ICO embedded BMP biSizeImage inconsistent with payload length');
    }
  }
}

function pngChannelsForColorType(colorType: number): number {
  switch (colorType) {
    case 0:
      return 1;
    case 2:
      return 3;
    case 3:
      return 1;
    case 4:
      return 2;
    case 6:
      return 4;
    default:
      throw new Error(`Unsupported PNG color type: ${colorType}`);
  }
}

/**
 * 完整载荷/位流级图片二进制解码器（10F P0-10 & 10I R2 P0-13，绝非仅查头尾或魔数）：
 * - PNG：逐块校验 CRC32、强制 IHDR 首位 + 非空 IDAT + IEND 终结、完整 zlib inflate + scanline 逐行解滤（含 Adam7）与像素尺寸核验；
 * - JPEG：完整校验 DQT / SOF 组件表 / DHT 规范霍夫曼表 / SOS 头，并真实逐 MCU 解码霍夫曼熵编码位流与 EOI 终结；
 * - GIF：完整校验逻辑屏、色表、Image Descriptor 边界、LZW 最小码宽、子块完整性，并真实执行 LZW 位流解码核对总像素数与 0x3B Trailer；
 * - WebP：完整校验 RIFF 长度、VP8X、有损 VP8 关键帧头与分区长度、无损 VP8L 真实位流（前缀码 + 全量像素解码）；
 * - ICO：逐条边界校验并真实解码内嵌 PNG 或 BMP（BITMAPINFOHEADER + XOR/AND 像素载荷）；
 * - SVG：严格无 NUL UTF-8 解码、尺寸核验与完整安全策略审计（生产 sanitizeOrValidateSvgPayload + SMIL/DOCTYPE/feImage/xml:base/data URI 预算审计）。
 */
export function decodeImageDimensionsFromBytes(
  format: string,
  bytes: Uint8Array,
): { width: number; height: number } {
  const norm = format.trim().toLowerCase() === 'jpeg' ? 'jpg' : format.trim().toLowerCase();
  if (norm === 'png') {
    const pngSig = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];
    if (bytes.length < 33 || pngSig.some((b, idx) => bytes[idx] !== b)) {
      throw new Error('Invalid PNG signature or truncated header');
    }
    let pos = 8;
    let width = 0;
    let height = 0;
    let bitDepth = 0;
    let colorType = 0;
    let interlace = 0;
    let seenIhdr = false;
    let seenPlte = false;
    let seenIdat = false;
    let seenIend = false;
    const idatChunks: Uint8Array[] = [];

    while (pos < bytes.length) {
      if (pos + 12 > bytes.length) {
        throw new Error('Truncated PNG chunk header');
      }
      const chunkLen = readU32BE(bytes, pos);
      for (let t = 4; t < 8; t += 1) {
        const ch = bytes[pos + t];
        const isAsciiAlpha = (ch >= 0x41 && ch <= 0x5a) || (ch >= 0x61 && ch <= 0x7a);
        if (!isAsciiAlpha) {
          throw new Error('Invalid PNG chunk type bytes');
        }
      }
      const chunkType = String.fromCharCode(
        bytes[pos + 4],
        bytes[pos + 5],
        bytes[pos + 6],
        bytes[pos + 7],
      );
      const dataStart = pos + 8;
      const dataEnd = dataStart + chunkLen;
      if (dataEnd + 4 > bytes.length) {
        throw new Error(`Truncated PNG chunk "${chunkType}" payload`);
      }
      const expectedCrc = readU32BE(bytes, dataEnd);
      const actualCrc = crc32Bytes(bytes.subarray(pos + 4, dataEnd));
      if (expectedCrc !== actualCrc) {
        throw new Error(`Invalid PNG chunk "${chunkType}" CRC32`);
      }

      if (!seenIhdr) {
        if (chunkType !== 'IHDR' || chunkLen !== 13) {
          throw new Error('PNG first chunk must be valid 13-byte IHDR');
        }
        width = readU32BE(bytes, dataStart);
        height = readU32BE(bytes, dataStart + 4);
        bitDepth = bytes[dataStart + 8];
        colorType = bytes[dataStart + 9];
        const compression = bytes[dataStart + 10];
        const filterMethod = bytes[dataStart + 11];
        interlace = bytes[dataStart + 12];
        if (
          width <= 0 ||
          height <= 0 ||
          width > 0x7fffffff ||
          height > 0x7fffffff ||
          !isValidPngBitDepth(colorType, bitDepth) ||
          compression !== 0 ||
          filterMethod !== 0 ||
          (interlace !== 0 && interlace !== 1)
        ) {
          throw new Error('Invalid PNG IHDR dimensions or metadata fields');
        }
        seenIhdr = true;
      } else if (chunkType === 'PLTE') {
        if (seenIdat || chunkLen === 0 || chunkLen % 3 !== 0) {
          throw new Error('Invalid PNG PLTE chunk ordering or length');
        }
        seenPlte = true;
      } else if (chunkType === 'IDAT') {
        seenIdat = true;
        idatChunks.push(bytes.subarray(dataStart, dataEnd));
      } else if (chunkType === 'IEND') {
        if (chunkLen !== 0) {
          throw new Error('PNG IEND chunk must have zero length');
        }
        seenIend = true;
        pos = dataEnd + 4;
        break;
      }
      pos = dataEnd + 4;
    }

    if (!seenIhdr || !seenIend) {
      throw new Error('Truncated PNG stream: missing IEND chunk');
    }
    if (pos !== bytes.length) {
      throw new Error('Unexpected trailing bytes after PNG IEND chunk');
    }
    if (colorType === 3 && !seenPlte) {
      throw new Error('Indexed PNG missing required PLTE chunk');
    }
    const totalIdatLen = idatChunks.reduce((sum, chunk) => sum + chunk.byteLength, 0);
    if (totalIdatLen === 0) {
      throw new Error('Truncated PNG stream: missing IDAT image data');
    }

    const combinedIdat = new Uint8Array(totalIdatLen);
    let writeOff = 0;
    for (const chunk of idatChunks) {
      combinedIdat.set(chunk, writeOff);
      writeOff += chunk.byteLength;
    }

    // 真实 zlib 解压 + 逐扫描线解滤与像素尺寸核验
    const inflated = inflateSync(combinedIdat);
    const channels = pngChannelsForColorType(colorType);
    const bitsPerPixel = channels * bitDepth;
    if (interlace === 0) {
      const pass = unfilterPngPass(inflated, 0, width, height, bitsPerPixel);
      if (pass.nextOffset !== inflated.byteLength) {
        throw new Error(
          `PNG decoded scanline length mismatch: expected ${pass.nextOffset}, got ${inflated.byteLength}`,
        );
      }
      const expectedDecodedBytes = height * Math.ceil((width * bitsPerPixel) / 8);
      if (pass.decodedPixels.byteLength !== expectedDecodedBytes) {
        throw new Error('PNG unfiltered pixel buffer size mismatch');
      }
    } else {
      const xStart = [0, 4, 0, 2, 0, 1, 0];
      const yStart = [0, 0, 4, 0, 2, 0, 1];
      const xStep = [8, 8, 4, 4, 2, 2, 1];
      const yStep = [8, 8, 8, 4, 4, 2, 2];
      let offset = 0;
      let decodedPixelsCount = 0;
      for (let p = 0; p < 7; p += 1) {
        const pw = width > xStart[p] ? Math.ceil((width - xStart[p]) / xStep[p]) : 0;
        const ph = height > yStart[p] ? Math.ceil((height - yStart[p]) / yStep[p]) : 0;
        if (pw > 0 && ph > 0) {
          const pass = unfilterPngPass(inflated, offset, pw, ph, bitsPerPixel);
          offset = pass.nextOffset;
          decodedPixelsCount += pw * ph;
        }
      }
      if (offset !== inflated.byteLength || decodedPixelsCount !== width * height) {
        throw new Error('PNG Adam7 decoded scanline or pixel count mismatch');
      }
    }
    return { width, height };
  }

  if (norm === 'jpg') {
    if (bytes.length < 20 || bytes[0] !== 0xff || bytes[1] !== 0xd8) {
      throw new Error('Invalid JPEG SOI');
    }
    let pos = 2;
    let width = 0;
    let height = 0;
    let sofMarker = 0;
    let seenSof = false;
    let seenSos = false;
    let seenEoi = false;
    const dqtTables = new Set<number>();
    const huffTables = new Map<number, Map<number, Map<number, number>>>();
    const sofComponents: Array<{ id: number; h: number; v: number; qTable: number }> = [];

    while (pos + 2 <= bytes.length) {
      if (bytes[pos] !== 0xff) {
        throw new Error('Invalid JPEG marker alignment');
      }
      while (pos < bytes.length && bytes[pos] === 0xff) {
        pos += 1;
      }
      if (pos >= bytes.length) {
        throw new Error('Truncated JPEG marker');
      }
      const marker = bytes[pos];
      pos += 1;
      if (marker === 0xd9) {
        seenEoi = true;
        break;
      }
      if (marker === 0x01 || (marker >= 0xd0 && marker <= 0xd8)) {
        continue;
      }
      if (pos + 2 > bytes.length) {
        throw new Error('Truncated JPEG segment length');
      }
      const segLen = readU16BE(bytes, pos);
      if (segLen < 2 || pos + segLen > bytes.length) {
        throw new Error('Invalid or truncated JPEG segment');
      }
      const segBodyStart = pos + 2;
      const segEnd = pos + segLen;

      if (marker === 0xdb) {
        // DQT 量化表解析与长度核验
        let p = segBodyStart;
        while (p < segEnd) {
          const pq = bytes[p] >>> 4;
          const tq = bytes[p] & 0x0f;
          p += 1;
          if ((pq !== 0 && pq !== 1) || tq > 3) {
            throw new Error('Invalid JPEG DQT header');
          }
          const tableBytes = pq === 0 ? 64 : 128;
          if (p + tableBytes > segEnd) {
            throw new Error('Truncated JPEG DQT quantization table');
          }
          dqtTables.add(tq);
          p += tableBytes;
        }
      } else if (marker === 0xc4) {
        // DHT 规范霍夫曼表解析与编码表构造
        let p = segBodyStart;
        while (p < segEnd) {
          const tc = bytes[p] >>> 4;
          const th = bytes[p] & 0x0f;
          p += 1;
          if ((tc !== 0 && tc !== 1) || th > 3 || p + 16 > segEnd) {
            throw new Error('Invalid or truncated JPEG DHT header');
          }
          let totalSyms = 0;
          for (let i = 0; i < 16; i += 1) {
            totalSyms += bytes[p + i];
          }
          if (totalSyms === 0 || totalSyms > 256 || p + 16 + totalSyms > segEnd) {
            throw new Error('Invalid or truncated JPEG DHT symbol table');
          }
          const byLen = new Map<number, Map<number, number>>();
          let code = 0;
          let symOff = p + 16;
          for (let bitLen = 1; bitLen <= 16; bitLen += 1) {
            const count = bytes[p + bitLen - 1];
            if (count > 0) {
              const lenMap = new Map<number, number>();
              for (let k = 0; k < count; k += 1) {
                if (code >= 1 << bitLen) {
                  throw new Error('Invalid JPEG DHT Huffman code overflow');
                }
                lenMap.set(code, bytes[symOff]);
                symOff += 1;
                code += 1;
              }
              byLen.set(bitLen, lenMap);
            }
            code <<= 1;
          }
          huffTables.set((tc << 4) | th, byLen);
          p = symOff;
        }
      } else if (marker === 0xc0 || marker === 0xc1 || marker === 0xc2) {
        if (segLen < 8) {
          throw new Error('Truncated JPEG SOF header');
        }
        const precision = bytes[segBodyStart];
        height = readU16BE(bytes, segBodyStart + 1);
        width = readU16BE(bytes, segBodyStart + 3);
        const numComps = bytes[segBodyStart + 5];
        if (
          (precision !== 8 && precision !== 12) ||
          width <= 0 ||
          height <= 0 ||
          numComps < 1 ||
          numComps > 4 ||
          segLen !== 8 + 3 * numComps
        ) {
          throw new Error('Invalid JPEG SOF metadata or component table');
        }
        sofComponents.length = 0;
        for (let c = 0; c < numComps; c += 1) {
          const cOff = segBodyStart + 6 + c * 3;
          const id = bytes[cOff];
          const sampling = bytes[cOff + 1];
          const h = sampling >>> 4;
          const v = sampling & 0x0f;
          const qTable = bytes[cOff + 2];
          if (h < 1 || h > 4 || v < 1 || v > 4 || qTable > 3 || !dqtTables.has(qTable)) {
            throw new Error('Invalid JPEG SOF component sampling or missing DQT');
          }
          sofComponents.push({ id, h, v, qTable });
        }
        sofMarker = marker;
        seenSof = true;
      }

      pos = segEnd;
      if (marker === 0xda) {
        if (!seenSof) {
          throw new Error('JPEG SOS appeared before SOF');
        }
        const ns = bytes[segBodyStart];
        if (ns < 1 || ns > sofComponents.length || segLen !== 6 + 2 * ns) {
          throw new Error('Invalid JPEG SOS header component count or length');
        }
        const scanComps: Array<{
          comp: { id: number; h: number; v: number; qTable: number };
          td: number;
          ta: number;
        }> = [];
        for (let i = 0; i < ns; i += 1) {
          const cs = bytes[segBodyStart + 1 + i * 2];
          const tdTa = bytes[segBodyStart + 2 + i * 2];
          const td = tdTa >>> 4;
          const ta = tdTa & 0x0f;
          const comp = sofComponents.find((item) => item.id === cs);
          if (!comp) {
            throw new Error(`JPEG SOS references unknown component ${cs}`);
          }
          if (sofMarker === 0xc0 || sofMarker === 0xc1) {
            if (!huffTables.has(td) || !huffTables.has(0x10 | ta)) {
              throw new Error('JPEG SOS references undefined Huffman table');
            }
          }
          scanComps.push({ comp, td, ta });
        }
        const ss = bytes[segBodyStart + 1 + ns * 2];
        const se = bytes[segBodyStart + 2 + ns * 2];
        const ahal = bytes[segBodyStart + 3 + ns * 2];
        if (ss > se || se > 63) {
          throw new Error('Invalid JPEG SOS spectral selection bounds');
        }

        seenSos = true;
        const unstuffed: number[] = [];
        let scanTerminated = false;
        while (pos < bytes.length) {
          if (bytes[pos] === 0xff) {
            if (pos + 1 >= bytes.length) {
              throw new Error('Truncated JPEG entropy stream');
            }
            const next = bytes[pos + 1];
            if (next === 0x00) {
              unstuffed.push(0xff);
              pos += 2;
              continue;
            }
            if (next === 0xff) {
              pos += 1;
              continue;
            }
            if (next >= 0xd0 && next <= 0xd7) {
              pos += 2;
              continue;
            }
            if (next === 0xd9) {
              seenEoi = true;
              pos += 2;
              scanTerminated = true;
              break;
            }
            if (sofMarker === 0xc2 && (next === 0xda || next === 0xc4 || next === 0xdd)) {
              scanTerminated = true;
              break;
            }
            throw new Error(
              `Unexpected JPEG marker 0xFF${next.toString(16)} inside SOS entropy stream`,
            );
          }
          unstuffed.push(bytes[pos]);
          pos += 1;
        }
        if (!scanTerminated || unstuffed.length === 0) {
          throw new Error('Incomplete or empty JPEG SOS entropy payload');
        }

        // 基线 JPEG 执行完整逐 MCU 霍夫曼熵编码位流解码校验
        if ((sofMarker === 0xc0 || sofMarker === 0xc1) && ss === 0 && se === 63 && ahal === 0) {
          let bytePos = 0;
          let bitOffset = 0;
          const readBit = (): number => {
            if (bytePos >= unstuffed.length) {
              throw new Error('Truncated JPEG entropy bitstream');
            }
            const bit = (unstuffed[bytePos] >>> (7 - bitOffset)) & 1;
            bitOffset += 1;
            if (bitOffset === 8) {
              bitOffset = 0;
              bytePos += 1;
            }
            return bit;
          };
          const decodeHuff = (table: Map<number, Map<number, number>>): number => {
            let code = 0;
            for (let len = 1; len <= 16; len += 1) {
              code = (code << 1) | readBit();
              const sym = table.get(len)?.get(code);
              if (sym !== undefined) {
                return sym;
              }
            }
            throw new Error('Invalid JPEG Huffman code in entropy bitstream');
          };

          const maxH = Math.max(...sofComponents.map((c) => c.h));
          const maxV = Math.max(...sofComponents.map((c) => c.v));
          const mcusX = ns === 1 ? Math.ceil(width / 8) : Math.ceil(width / (8 * maxH));
          const mcusY = ns === 1 ? Math.ceil(height / 8) : Math.ceil(height / (8 * maxV));
          const totalMcus = mcusX * mcusY;

          for (let mcu = 0; mcu < totalMcus; mcu += 1) {
            for (const sc of scanComps) {
              const dcTable = huffTables.get(sc.td)!;
              const acTable = huffTables.get(0x10 | sc.ta)!;
              const blockCount = ns === 1 ? 1 : sc.comp.h * sc.comp.v;
              for (let blk = 0; blk < blockCount; blk += 1) {
                const dcCat = decodeHuff(dcTable);
                if (dcCat > 11) {
                  throw new Error(`Invalid JPEG DC Huffman category ${dcCat}`);
                }
                for (let b = 0; b < dcCat; b += 1) {
                  readBit();
                }
                let k = 1;
                while (k <= 63) {
                  const rs = decodeHuff(acTable);
                  if (rs === 0x00) {
                    break;
                  }
                  const run = rs >>> 4;
                  const size = rs & 0x0f;
                  if (size === 0) {
                    if (run === 15) {
                      k += 16;
                      if (k > 64) {
                        throw new Error('JPEG AC ZRL exceeds 64 coefficients');
                      }
                      continue;
                    }
                    throw new Error(`Invalid JPEG AC symbol 0x${rs.toString(16)}`);
                  }
                  if (size > 10) {
                    throw new Error(`Invalid JPEG AC magnitude size ${size}`);
                  }
                  k += run;
                  if (k > 63) {
                    throw new Error('JPEG AC coefficient index out of bounds');
                  }
                  for (let b = 0; b < size; b += 1) {
                    readBit();
                  }
                  k += 1;
                }
              }
            }
          }

          if (bitOffset > 0) {
            const padBits = 8 - bitOffset;
            const mask = (1 << padBits) - 1;
            if ((unstuffed[bytePos] & mask) !== mask) {
              throw new Error('Invalid JPEG entropy trailing padding bits');
            }
            bytePos += 1;
          }
          if (bytePos !== unstuffed.length) {
            throw new Error('Unexpected trailing unconsumed bytes in JPEG entropy stream');
          }
        }

        if (seenEoi) {
          break;
        }
      }
    }
    if (!seenSof || !seenSos || !seenEoi || pos !== bytes.length) {
      throw new Error('Incomplete JPEG stream: missing SOF/SOS/EOI or trailing garbage');
    }
    return { width, height };
  }

  if (norm === 'svg') {
    for (let i = 0; i < bytes.byteLength; i += 1) {
      if (bytes[i] === 0) {
        throw new Error('Invalid SVG payload containing NUL byte');
      }
    }
    const cleanBytes =
      bytes.byteLength >= 3 && bytes[0] === 0xef && bytes[1] === 0xbb && bytes[2] === 0xbf
        ? bytes.subarray(3)
        : bytes;
    const text = new TextDecoder('utf-8', { fatal: true }).decode(cleanBytes);
    if (!/<svg(?:[\s/>]|$)/i.test(text) || !/<\/svg\s*>/i.test(text)) {
      throw new Error('Invalid or unclosed SVG');
    }

    // 完整 SVG 安全策略审计（复用生产 sanitizeOrValidateSvgPayload + 后端同源 SMIL/DOCTYPE/feImage/xml:base/data URI 拦截）
    const prodAudit = auditSvgSecurityWithProduction(text);
    if (!prodAudit.safe) {
      throw new Error(`SVG security policy violation: ${prodAudit.violations.join(', ')}`);
    }
    const extraPolicyChecks: ReadonlyArray<readonly [RegExp, string]> = [
      [/<!\s*doctype\b/i, 'forbidden_doctype'],
      [/<\s*(?:animate|set|animatetransform|animatemotion)\b/i, 'forbidden_smil_animation'],
      [/<\s*feimage\b/i, 'forbidden_fe_image'],
      [/\bxml\s*:\s*base\s*=/i, 'forbidden_xml_base'],
      [/(?:href|src)\s*=\s*["']?\s*data\s*:/i, 'forbidden_data_uri'],
    ];
    for (const [pattern, code] of extraPolicyChecks) {
      if (pattern.test(text)) {
        throw new Error(`SVG security policy violation: ${code}`);
      }
    }

    const wMatch = /\bwidth="(\d+(?:\.\d+)?)(?:px)?"/i.exec(text);
    const hMatch = /\bheight="(\d+(?:\.\d+)?)(?:px)?"/i.exec(text);
    const vbMatch =
      /\bviewBox="\s*[-+]?\d+(?:\.\d+)?[\s,]+[-+]?\d+(?:\.\d+)?[\s,]+(\d+(?:\.\d+)?)[\s,]+(\d+(?:\.\d+)?)\s*"/i.exec(
        text,
      );
    let width = wMatch ? Math.round(Number.parseFloat(wMatch[1])) : 0;
    let height = hMatch ? Math.round(Number.parseFloat(hMatch[1])) : 0;
    if ((width <= 0 || height <= 0) && vbMatch) {
      const vbW = Number.parseFloat(vbMatch[1]);
      const vbH = Number.parseFloat(vbMatch[2]);
      if (vbW > 0 && vbH > 0) {
        if (width <= 0 && height <= 0) {
          width = Math.round(vbW);
          height = Math.round(vbH);
        } else if (width > 0 && height <= 0) {
          height = Math.max(1, Math.round((width * vbH) / vbW));
        } else if (height > 0 && width <= 0) {
          width = Math.max(1, Math.round((height * vbW) / vbH));
        }
      }
    }
    if (width <= 0 || height <= 0) {
      throw new Error('Invalid SVG dimensions');
    }
    return { width, height };
  }

  if (norm === 'webp') {
    if (
      bytes.length < 20 ||
      String.fromCharCode(...bytes.subarray(0, 4)) !== 'RIFF' ||
      String.fromCharCode(...bytes.subarray(8, 12)) !== 'WEBP'
    ) {
      throw new Error('Invalid WebP RIFF header');
    }
    const riffSize = readU32LE(bytes, 4);
    if (8 + riffSize > bytes.length || riffSize < 12 || bytes.length > 8 + riffSize + 1) {
      throw new Error('Truncated WebP RIFF payload');
    }
    const riffEnd = 8 + riffSize;
    let pos = 12;
    let vp8xDims: { width: number; height: number } | null = null;
    let payloadDims: { width: number; height: number } | null = null;

    while (pos + 8 <= riffEnd) {
      const fourCc = String.fromCharCode(...bytes.subarray(pos, pos + 4));
      const chunkSize = readU32LE(bytes, pos + 4);
      const dataStart = pos + 8;
      const dataEnd = dataStart + chunkSize;
      if (dataEnd > riffEnd) {
        throw new Error(`Truncated WebP chunk "${fourCc}"`);
      }
      if (fourCc === 'VP8X') {
        if (chunkSize !== 10) {
          throw new Error('Truncated or invalid WebP VP8X chunk');
        }
        vp8xDims = {
          width:
            1 + (bytes[dataStart + 4] | (bytes[dataStart + 5] << 8) | (bytes[dataStart + 6] << 16)),
          height:
            1 + (bytes[dataStart + 7] | (bytes[dataStart + 8] << 8) | (bytes[dataStart + 9] << 16)),
        };
      } else if (fourCc === 'VP8L') {
        if (chunkSize < 6 || bytes[dataStart] !== 0x2f) {
          throw new Error('Invalid or truncated WebP VP8L bitstream');
        }
        const headerBits = readU32LE(bytes, dataStart + 1);
        const version = (headerBits >>> 29) & 0x07;
        if (version !== 0) {
          throw new Error(`Unsupported WebP VP8L version: ${version}`);
        }
        const w = (headerBits & 0x3fff) + 1;
        const h = ((headerBits >>> 14) & 0x3fff) + 1;

        // 真实解码 VP8L 无损压缩位流（变换标记、颜色缓存、5 组前缀码与全量 w*h 像素流）
        const reader = new LsbBitStreamReader(
          bytes.subarray(dataStart + 5, dataEnd),
          'WebP VP8L',
        );
        while (reader.readBits(1) === 1) {
          const transformType = reader.readBits(2);
          if (transformType === 2) {
            continue; // SubtractGreen 无额外参数
          }
          throw new Error(`Unsupported or corrupted WebP VP8L transform ${transformType}`);
        }
        let colorCacheSize = 0;
        if (reader.readBits(1) === 1) {
          const colorCacheBits = reader.readBits(4);
          if (colorCacheBits < 1 || colorCacheBits > 11) {
            throw new Error(`Invalid WebP VP8L color cache bits: ${colorCacheBits}`);
          }
          colorCacheSize = 1 << colorCacheBits;
        }
        if (reader.readBits(1) === 1) {
          throw new Error('Unsupported or corrupted WebP VP8L meta prefix header');
        }

        const greenAlphabet = 256 + 24 + colorCacheSize;
        const decodeGreen = readVp8lPrefixCode(reader, greenAlphabet);
        const decodeRed = readVp8lPrefixCode(reader, 256);
        const decodeBlue = readVp8lPrefixCode(reader, 256);
        const decodeAlpha = readVp8lPrefixCode(reader, 256);
        const decodeDist = readVp8lPrefixCode(reader, 40);

        let remainingPixels = w * h;
        while (remainingPixels > 0) {
          const greenSym = decodeGreen(reader);
          if (greenSym < 256) {
            decodeRed(reader);
            decodeBlue(reader);
            decodeAlpha(reader);
            remainingPixels -= 1;
          } else if (greenSym < 256 + 24) {
            const copyLen = decodeVp8lPrefixValue(greenSym - 256, reader);
            const distSym = decodeDist(reader);
            decodeVp8lPrefixValue(distSym, reader);
            if (copyLen <= 0 || copyLen > remainingPixels) {
              throw new Error('Invalid WebP VP8L LZ77 copy length');
            }
            remainingPixels -= copyLen;
          } else if (colorCacheSize > 0 && greenSym < greenAlphabet) {
            remainingPixels -= 1;
          } else {
            throw new Error(`Invalid WebP VP8L pixel symbol: ${greenSym}`);
          }
        }
        if (reader.remainingBits() >= 8) {
          throw new Error('Unexpected trailing unconsumed bytes in WebP VP8L bitstream');
        }
        payloadDims = { width: w, height: h };
      } else if (fourCc === 'VP8 ') {
        if (chunkSize < 12) {
          throw new Error('Truncated WebP VP8 frame payload');
        }
        const frameTag =
          bytes[dataStart] | (bytes[dataStart + 1] << 8) | (bytes[dataStart + 2] << 16);
        const isKeyframe = (frameTag & 1) === 0;
        const version = (frameTag >>> 1) & 7;
        const showFrame = (frameTag >>> 4) & 1;
        const firstPartSize = frameTag >>> 5;
        if (
          !isKeyframe ||
          version > 3 ||
          showFrame !== 1 ||
          firstPartSize < 2 ||
          10 + firstPartSize > chunkSize ||
          bytes[dataStart + 3] !== 0x9d ||
          bytes[dataStart + 4] !== 0x01 ||
          bytes[dataStart + 5] !== 0x2a
        ) {
          throw new Error('Invalid WebP VP8 keyframe header or partition length');
        }
        payloadDims = {
          width: readU16LE(bytes, dataStart + 6) & 0x3fff,
          height: readU16LE(bytes, dataStart + 8) & 0x3fff,
        };
      }
      pos = dataEnd + (chunkSize % 2);
    }
    if (payloadDims === null || payloadDims.width <= 0 || payloadDims.height <= 0) {
      throw new Error('Incomplete WebP stream: missing VP8L/VP8 image chunk');
    }
    if (
      vp8xDims !== null &&
      (vp8xDims.width !== payloadDims.width || vp8xDims.height !== payloadDims.height)
    ) {
      throw new Error('WebP VP8X canvas dimensions do not match bitstream dimensions');
    }
    return payloadDims;
  }

  if (norm === 'gif') {
    const header = bytes.length >= 6 ? String.fromCharCode(...bytes.subarray(0, 6)) : '';
    if (bytes.length < 20 || (header !== 'GIF89a' && header !== 'GIF87a')) {
      throw new Error('Invalid GIF header');
    }
    const width = readU16LE(bytes, 6);
    const height = readU16LE(bytes, 8);
    if (width <= 0 || height <= 0) {
      throw new Error('Invalid GIF logical screen dimensions');
    }
    const packed = bytes[10];
    const gctBytes = (packed & 0x80) !== 0 ? 3 * (1 << ((packed & 0x07) + 1)) : 0;
    let pos = 13 + gctBytes;
    if (pos >= bytes.length) {
      throw new Error('Truncated GIF global color table');
    }
    let seenImage = false;
    let seenTrailer = false;

    while (pos < bytes.length) {
      const introducer = bytes[pos];
      pos += 1;
      if (introducer === 0x3b) {
        seenTrailer = true;
        break;
      }
      if (introducer === 0x21) {
        if (pos >= bytes.length) {
          throw new Error('Truncated GIF extension block');
        }
        pos += 1;
        let extTerminated = false;
        while (pos < bytes.length) {
          const subLen = bytes[pos];
          pos += 1;
          if (subLen === 0) {
            extTerminated = true;
            break;
          }
          if (pos + subLen > bytes.length) {
            throw new Error('Truncated GIF extension sub-block');
          }
          pos += subLen;
        }
        if (!extTerminated) {
          throw new Error('Unterminated GIF extension sub-block');
        }
        continue;
      }
      if (introducer === 0x2c) {
        if (pos + 9 > bytes.length) {
          throw new Error('Truncated GIF image descriptor');
        }
        const frameLeft = readU16LE(bytes, pos);
        const frameTop = readU16LE(bytes, pos + 2);
        const frameW = readU16LE(bytes, pos + 4);
        const frameH = readU16LE(bytes, pos + 6);
        const imgPacked = bytes[pos + 8];
        pos += 9;
        if (
          frameW <= 0 ||
          frameH <= 0 ||
          frameLeft + frameW > width ||
          frameTop + frameH > height
        ) {
          throw new Error('Invalid GIF image frame bounds');
        }
        if ((imgPacked & 0x80) !== 0) {
          const lctBytes = 3 * (1 << ((imgPacked & 0x07) + 1));
          if (pos + lctBytes > bytes.length) {
            throw new Error('Truncated GIF local color table');
          }
          pos += lctBytes;
        }
        if (pos >= bytes.length) {
          throw new Error('Truncated GIF LZW minimum code size');
        }
        const minCodeSize = bytes[pos];
        if (minCodeSize < 2 || minCodeSize > 8) {
          throw new Error(`Invalid GIF LZW minCodeSize: ${minCodeSize}`);
        }
        pos += 1;
        const lzwChunks: Uint8Array[] = [];
        let lzwDataBytes = 0;
        let terminated = false;
        while (pos < bytes.length) {
          const subLen = bytes[pos];
          pos += 1;
          if (subLen === 0) {
            terminated = true;
            break;
          }
          if (pos + subLen > bytes.length) {
            throw new Error('Truncated GIF LZW sub-block');
          }
          lzwChunks.push(bytes.subarray(pos, pos + subLen));
          lzwDataBytes += subLen;
          pos += subLen;
        }
        if (!terminated || lzwDataBytes === 0) {
          throw new Error('Incomplete GIF LZW image data');
        }

        // 真实执行 GIF LZW 位流解码并核验像素总数与 EOI 终结码
        const lzwBytes = new Uint8Array(lzwDataBytes);
        let lzwOff = 0;
        for (const chunk of lzwChunks) {
          lzwBytes.set(chunk, lzwOff);
          lzwOff += chunk.byteLength;
        }
        const lzwReader = new LsbBitStreamReader(lzwBytes, 'GIF LZW');
        const clearCode = 1 << minCodeSize;
        const eoiCode = clearCode + 1;
        const expectedPixels = frameW * frameH;
        const entryLen = new Uint16Array(4096);
        for (let c = 0; c < clearCode; c += 1) {
          entryLen[c] = 1;
        }
        let codeSize = minCodeSize + 1;
        let nextCode = eoiCode + 1;
        let prevCode = -1;
        let decodedPixels = 0;
        let sawEoi = false;

        while (true) {
          const code = lzwReader.readBits(codeSize);
          if (code === clearCode) {
            codeSize = minCodeSize + 1;
            nextCode = eoiCode + 1;
            prevCode = -1;
            continue;
          }
          if (code === eoiCode) {
            sawEoi = true;
            break;
          }
          let outLen = 0;
          if (code < clearCode) {
            outLen = 1;
          } else if (code < nextCode) {
            outLen = entryLen[code];
          } else if (code === nextCode && prevCode !== -1) {
            outLen = entryLen[prevCode] + 1;
          } else {
            throw new Error(`Invalid GIF LZW code ${code} (table size ${nextCode})`);
          }
          decodedPixels += outLen;
          if (decodedPixels > expectedPixels) {
            throw new Error('GIF LZW decoded pixel count exceeds frame dimensions');
          }
          if (prevCode !== -1 && nextCode < 4096) {
            entryLen[nextCode] = entryLen[prevCode] + 1;
            nextCode += 1;
            if (nextCode === 1 << codeSize && codeSize < 12) {
              codeSize += 1;
            }
          }
          prevCode = code;
        }
        if (!sawEoi || decodedPixels !== expectedPixels) {
          throw new Error(
            `GIF LZW decoded pixel count mismatch: expected ${expectedPixels}, got ${decodedPixels}`,
          );
        }
        seenImage = true;
        continue;
      }
      throw new Error(`Unexpected GIF block introducer: 0x${introducer.toString(16)}`);
    }
    if (!seenImage || !seenTrailer) {
      throw new Error('Incomplete GIF stream: missing image frame or 0x3B trailer');
    }
    return { width, height };
  }

  if (norm === 'ico') {
    if (
      bytes.length < 22 ||
      bytes[0] !== 0x00 ||
      bytes[1] !== 0x00 ||
      bytes[2] !== 0x01 ||
      bytes[3] !== 0x00
    ) {
      throw new Error('Invalid ICO header');
    }
    const count = readU16LE(bytes, 4);
    const dirEnd = 6 + count * 16;
    if (count === 0 || dirEnd > bytes.length) {
      throw new Error('Invalid ICO directory entry count');
    }
    const pngSig = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];
    let maxW = 0;
    let maxH = 0;
    for (let i = 0; i < count; i += 1) {
      const off = 6 + i * 16;
      const w = bytes[off] === 0 ? 256 : bytes[off];
      const h = bytes[off + 1] === 0 ? 256 : bytes[off + 1];
      const payloadLen = readU32LE(bytes, off + 8);
      const payloadOff = readU32LE(bytes, off + 12);
      if (payloadLen === 0 || payloadOff < dirEnd || payloadOff + payloadLen > bytes.length) {
        throw new Error('Truncated ICO entry payload');
      }
      const entryBytes = bytes.subarray(payloadOff, payloadOff + payloadLen);
      const isEmbeddedPng =
        entryBytes.byteLength >= 8 && pngSig.every((b, idx) => entryBytes[idx] === b);
      if (isEmbeddedPng) {
        const inner = decodeImageDimensionsFromBytes('png', entryBytes);
        if (inner.width !== w || inner.height !== h) {
          throw new Error('ICO entry PNG dimension mismatch');
        }
      } else {
        decodeEmbeddedBmpIconEntry(entryBytes, w, h);
      }
      if (w * h >= maxW * maxH) {
        maxW = w;
        maxH = h;
      }
    }
    return { width: maxW, height: maxH };
  }

  throw new Error(`Unsupported format: ${format}`);
}

/** 精确逐字节比对两段 Uint8Array */
export function bytesEqual(a: Uint8Array, b: Uint8Array): boolean {
  if (a.byteLength !== b.byteLength) {
    return false;
  }
  for (let i = 0; i < a.byteLength; i += 1) {
    if (a[i] !== b[i]) {
      return false;
    }
  }
  return true;
}

export interface RealImageSample {
  width: number;
  height: number;
  bytes: Uint8Array;
  fingerprint: string;
}

export interface SixFormatAcceptanceSample {
  format: 'png' | 'jpg' | 'svg' | 'webp' | 'gif' | 'ico';
  mimeType: string;
  head: RealImageSample;
  index: RealImageSample;
  worktree: RealImageSample;
}

/** 构建六类真实可解码图片三版本样本集（HEAD / Index / Working Tree 像素与字节两两不同） */
export function buildRealSixFormatSamples(): SixFormatAcceptanceSample[] {
  return [
    {
      format: 'png',
      mimeType: 'image/png',
      head: {
        width: 4,
        height: 3,
        bytes: makeValidPng(4, 3, [0x25, 0x63, 0xeb, 0xff]),
        fingerprint: 'sha256:ui-head-png',
      },
      index: {
        width: 8,
        height: 6,
        bytes: makeValidPng(8, 6, [0x16, 0xa3, 0x4a, 0xff]),
        fingerprint: 'sha256:ui-index-png',
      },
      worktree: {
        width: 12,
        height: 9,
        bytes: makeValidPng(12, 9, [0xea, 0x58, 0x0c, 0xff]),
        fingerprint: 'sha256:ui-wt-png',
      },
    },
    {
      format: 'jpg',
      mimeType: 'image/jpeg',
      head: {
        width: 6,
        height: 5,
        bytes: makeValidBaselineJpeg(6, 5, 1),
        fingerprint: 'sha256:ui-head-jpg',
      },
      index: {
        width: 12,
        height: 10,
        bytes: makeValidBaselineJpeg(12, 10, 2),
        fingerprint: 'sha256:ui-index-jpg',
      },
      worktree: {
        width: 20,
        height: 16,
        bytes: makeValidBaselineJpeg(20, 16, 3),
        fingerprint: 'sha256:ui-wt-jpg',
      },
    },
    {
      format: 'svg',
      mimeType: 'image/svg+xml',
      head: {
        width: 16,
        height: 16,
        bytes: makeValidSvgBytes(16, 16, 'head', '#2563eb'),
        fingerprint: 'sha256:ui-head-svg',
      },
      index: {
        width: 24,
        height: 20,
        bytes: makeValidSvgBytes(24, 20, 'index', '#16a34a'),
        fingerprint: 'sha256:ui-index-svg',
      },
      worktree: {
        width: 32,
        height: 28,
        bytes: makeValidSvgBytes(32, 28, 'wt', '#ea580c'),
        fingerprint: 'sha256:ui-wt-svg',
      },
    },
    {
      format: 'webp',
      mimeType: 'image/webp',
      head: {
        width: 4,
        height: 4,
        bytes: makeValidVp8lWebp(4, 4, 0x20),
        fingerprint: 'sha256:ui-head-webp',
      },
      index: {
        width: 8,
        height: 6,
        bytes: makeValidVp8lWebp(8, 6, 0x50),
        fingerprint: 'sha256:ui-index-webp',
      },
      worktree: {
        width: 16,
        height: 12,
        bytes: makeValidVp8lWebp(16, 12, 0x80),
        fingerprint: 'sha256:ui-wt-webp',
      },
    },
    {
      format: 'gif',
      mimeType: 'image/gif',
      head: {
        width: 3,
        height: 2,
        bytes: makeValidGif(3, 2, [0x00, 0x00, 0x00], [0x25, 0x63, 0xeb]),
        fingerprint: 'sha256:ui-head-gif',
      },
      index: {
        width: 6,
        height: 4,
        bytes: makeValidGif(6, 4, [0x10, 0x20, 0x30], [0x16, 0xa3, 0x4a]),
        fingerprint: 'sha256:ui-index-gif',
      },
      worktree: {
        width: 10,
        height: 7,
        bytes: makeValidGif(10, 7, [0x20, 0x10, 0x40], [0xea, 0x58, 0x0c]),
        fingerprint: 'sha256:ui-wt-gif',
      },
    },
    {
      format: 'ico',
      mimeType: 'image/x-icon',
      head: {
        width: 16,
        height: 16,
        bytes: makeValidIco([[16, 16, [0x25, 0x63, 0xeb, 0xff]]]),
        fingerprint: 'sha256:ui-head-ico',
      },
      index: {
        width: 32,
        height: 32,
        bytes: makeValidIco([
          [16, 16, [0x25, 0x63, 0xeb, 0xff]],
          [32, 32, [0x16, 0xa3, 0x4a, 0xff]],
        ]),
        fingerprint: 'sha256:ui-index-ico',
      },
      worktree: {
        width: 48,
        height: 48,
        bytes: makeValidIco([
          [16, 16, [0x25, 0x63, 0xeb, 0xff]],
          [24, 24, [0x7c, 0x3a, 0xed, 0xff]],
          [48, 48, [0xea, 0x58, 0x0c, 0xff]],
        ]),
        fingerprint: 'sha256:ui-wt-ico',
      },
    },
  ];
}

// ── 与组件 <script module> 契约对齐的共用类型 ──

export interface SvgSecurityValidationResult {
  safe: boolean;
  reason: string | null;
  violations: string[];
}

export interface ImageDeltaSummary {
  changeKind: 'modified' | 'added' | 'deleted' | 'empty';
  byteDelta: number | null;
  byteDeltaPercent: number | null;
  byteDeltaText: string;
  dimensionChangeText: string;
}

export interface ImagePreviewRequestContext {
  repoId: string;
  repoPath: string;
  basis: DiffBasis;
  stateVersion: number;
  indexVersion: number;
  side: 'old' | 'new';
  fingerprint: string;
  previewHandle: string;
  format: string;
}

export interface ResolvePreviewResult {
  bytes: Uint8Array | ArrayBuffer;
  mimeType?: string;
  contentType?: string;
  metadata?: {
    repoId?: string;
    basis?: DiffBasis;
    side?: 'old' | 'new';
    fingerprint?: string;
    previewHandle?: string;
    format?: string;
    width?: number;
    height?: number;
    byteSize?: number;
  };
}

export interface ImagePreviewSideState {
  side: 'old' | 'new';
  status: 'missing' | 'idle' | 'loading' | 'ready' | 'blocked' | 'error';
  src: string | null;
  errorMessage: string | null;
  securityViolations: string[];
  previewHandle: string | null;
  fingerprint: string | null;
}

export interface ImagePreviewSessionState {
  oldSide: ImagePreviewSideState;
  newSide: ImagePreviewSideState;
  activeHandles: string[];
  releasedHandles: string[];
  revokedObjectUrls: string[];
  droppedStaleCount: number;
  lastDroppedReason: string | null;
  disposed: boolean;
}

export interface ImagePreviewSessionManager {
  getState(): ImagePreviewSessionState;
  sync(
    diff: DiffResponse | null,
    previewSources?: Readonly<Record<string, ResolvePreviewResult | string>>,
  ): Promise<void>;
  markImageLoadError(
    side: 'old' | 'new',
    previewHandle: string | null,
    reason?: string,
  ): void;
  releaseAll(): Promise<void>;
  dispose(): Promise<void>;
}

export interface MetadataChangeDescription {
  kind: DiffResponse['kind'];
  title: string;
  summary: string;
  badgeLabel: string;
  basisLabel: string;
  hasPathChange: boolean;
  hasModeChange: boolean;
  isCompoundMetadata: boolean;
  hasContentChange: boolean;
  pathChangeText: string | null;
  modeChangeText: string | null;
  oldModeLabel: string;
  newModeLabel: string;
  contentIdentical: boolean;
}

export interface ActivityTaskRecordLike {
  taskId: string;
  operationId: string;
  status: 'running' | 'completed' | 'failed' | 'cancelled';
  cancelling: boolean;
  lines: readonly { text: string; stream: string }[];
  subscriptionActive: boolean;
}

export interface ActivityControllerLike {
  startTask(input: {
    taskId?: string;
    operationId?: string;
    repoId?: string | null;
    title: string;
    operationType: string;
    cancellable?: boolean;
    onCancel?: (task: ActivityTaskRecordLike) => void | Promise<void>;
  }): ActivityTaskRecordLike;
  getTask(taskId: string): ActivityTaskRecordLike | null;
  appendOutput(
    taskId: string,
    input: { stream: 'stdout' | 'stderr' | 'system'; text: string },
  ): boolean;
  bindTaskCleanup(taskId: string, cleanup: () => void): () => void;
  markCancelled(taskId: string): boolean;
  requestCancel(taskId: string): Promise<boolean>;
  completeTask(taskId: string, options?: { message?: string | null }): boolean;
  getActiveSubscriptionCount(taskId?: string): number;
  dispose(): void;
}

export type MockKeyboardEventInit = Partial<
  Pick<
    KeyboardEvent,
    'key' | 'code' | 'metaKey' | 'ctrlKey' | 'altKey' | 'shiftKey' | 'preventDefault'
  >
> & {
  target?: EventTarget | null;
};

/** 构造用于快捷键路由与焦点测试的受控 KeyboardEvent 替身 */
export function createMockKeyboardEvent(init: MockKeyboardEventInit): KeyboardEvent {
  let prevented = false;
  const customPrevent = init.preventDefault;
  const evt: KeyboardEvent = {
    bubbles: false,
    cancelBubble: false,
    cancelable: true,
    composed: false,
    currentTarget: null,
    get defaultPrevented() {
      return prevented;
    },
    eventPhase: 0,
    isTrusted: false,
    returnValue: true,
    srcElement: null,
    target: init.target ?? null,
    timeStamp: 0,
    type: 'keydown',
    composedPath: () => [],
    initEvent: () => {},
    preventDefault: () => {
      prevented = true;
      customPrevent?.();
    },
    stopImmediatePropagation: () => {},
    stopPropagation: () => {},
    NONE: 0,
    CAPTURING_PHASE: 1,
    AT_TARGET: 2,
    BUBBLING_PHASE: 3,
    detail: 0,
    view: null,
    which: 0,
    initUIEvent: () => {},
    altKey: init.altKey ?? false,
    charCode: 0,
    code: init.code ?? '',
    ctrlKey: init.ctrlKey ?? false,
    isComposing: false,
    key: init.key ?? '',
    keyCode: 0,
    location: 0,
    metaKey: init.metaKey ?? false,
    repeat: false,
    shiftKey: init.shiftKey ?? false,
    getModifierState: () => false,
    initKeyboardEvent: () => {},
    DOM_KEY_LOCATION_STANDARD: 0,
    DOM_KEY_LOCATION_LEFT: 1,
    DOM_KEY_LOCATION_RIGHT: 2,
    DOM_KEY_LOCATION_NUMPAD: 3,
  };
  return evt;
}

/** 构造仓库快照夹具 */
export function makeSnapshot(overrides: Partial<RepoSnapshot> = {}): RepoSnapshot {
  const defaultAllowed: AllowedActions = {
    hasStagedChanges: true,
    canCommit: true,
    canStage: true,
    canUnstage: true,
    canContinueOperation: false,
    canSkipOperation: false,
    canAbortOperation: false,
    canCreateBranchAtHead: true,
  };
  return {
    repoId: 'repo-ui-a',
    worktreePath: '/tmp/turret-ui-a',
    gitDirPath: '/tmp/turret-ui-a/.git',
    stateVersion: 2,
    indexVersion: 2,
    headKind: 'Normal',
    headBranch: 'main',
    headOid: 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa',
    operationKind: 'None',
    operationStep: null,
    operationTotal: null,
    conflictCount: 0,
    conflictedPaths: [],
    files: [
      {
        repoPath: 'src/index.ts',
        displayPath: 'src/index.ts',
        indexStatus: 'Modified',
        worktreeStatus: 'Modified',
        oldPath: null,
        isConflicted: false,
      },
    ],
    allowedActions: defaultAllowed,
    ...overrides,
  };
}

/** 构造图片 DiffResponse 夹具 */
export function makeImageDiffResponse(overrides: Partial<DiffResponse> = {}): DiffResponse {
  const oldPng = makeValidPng(4, 3, [0x25, 0x63, 0xeb, 0xff]);
  const newPng = makeValidPng(8, 6, [0x16, 0xa3, 0x4a, 0xff]);
  return {
    repoId: 'repo-ui-img',
    repoPath: 'assets/logo.png',
    displayPath: 'assets/logo.png',
    basis: 'Staged',
    kind: 'Image',
    stateVersion: 3,
    indexVersion: 2,
    requestId: 'req-ui-img-1',
    ignoreWhitespace: false,
    sourceFingerprint: 'fp-staged-logo-v2',
    totalLines: 0,
    totalBytes: newPng.byteLength,
    maxLineChars: 0,
    summaryOnly: false,
    truncatedReasons: [],
    oldMode: '100644',
    newMode: '100644',
    oldPath: 'assets/logo.png',
    newPath: 'assets/logo.png',
    hunkCount: 0,
    chunkIndex: 0,
    totalChunks: 1,
    offsetLines: 0,
    offsetBytes: 0,
    lines: [],
    chunks: [],
    contentText: null,
    imageDiff: {
      oldSide: {
        fingerprint: 'sha256:head-png-1111',
        previewHandle: 'preview://head-png-1111',
        width: 4,
        height: 3,
        byteSize: oldPng.byteLength,
        format: 'png',
      },
      newSide: {
        fingerprint: 'sha256:index-png-2222',
        previewHandle: 'preview://index-png-2222',
        width: 8,
        height: 6,
        byteSize: newPng.byteLength,
        format: 'png',
      },
    },
    ...overrides,
  };
}

export interface ActionCatalogAuditReport {
  valid: boolean;
  errors: string[];
}

/** 严格审计动作目录、快捷键冲突、Tauri 事件名合法性与必需处理器绑定完整性 */
export function validateActionCatalogAndBindings(
  catalog: readonly ActionDefinition[],
  requiredBoundActionIds: readonly string[],
  registeredHandlerIds: ReadonlySet<string>,
): ActionCatalogAuditReport {
  const errors: string[] = [];
  const seenIds = new Set<string>();
  const seenEventIds = new Set<string>();
  const macShortcutOwners = new Map<string, string>();
  const winShortcutOwners = new Map<string, string>();

  for (const action of catalog) {
    if (seenIds.has(action.id)) {
      errors.push(`Duplicate action id: ${action.id}`);
    }
    seenIds.add(action.id);

    if (seenEventIds.has(action.eventId)) {
      errors.push(`Duplicate eventId: ${action.eventId}`);
    }
    seenEventIds.add(action.eventId);

    if (action.eventId.includes('.') || !/^[A-Za-z0-9\-/:_]+$/.test(action.eventId)) {
      errors.push(`Illegal Tauri 2.13.1 eventId: ${action.eventId}`);
    }

    if (action.macosShortcut !== null) {
      const normalized = normalizeShortcut(action.macosShortcut);
      const existing = macShortcutOwners.get(normalized);
      if (existing !== undefined) {
        errors.push(`macOS shortcut conflict "${normalized}" between ${existing} and ${action.id}`);
      } else {
        macShortcutOwners.set(normalized, action.id);
      }
    }

    if (action.windowsShortcut !== null) {
      const normalized = normalizeShortcut(action.windowsShortcut);
      const existing = winShortcutOwners.get(normalized);
      if (existing !== undefined) {
        errors.push(
          `Windows shortcut conflict "${normalized}" between ${existing} and ${action.id}`,
        );
      } else {
        winShortcutOwners.set(normalized, action.id);
      }
    }
  }

  for (const reqId of requiredBoundActionIds) {
    if (!seenIds.has(reqId)) {
      errors.push(`Required bound actionId not in catalog: ${reqId}`);
    } else if (!registeredHandlerIds.has(reqId)) {
      errors.push(`Missing registered handler for delivered action: ${reqId}`);
    }
  }

  for (const regId of registeredHandlerIds) {
    if (!seenIds.has(regId)) {
      errors.push(`Registered handler points to unknown actionId: ${regId}`);
    }
  }

  return {
    valid: errors.length === 0,
    errors,
  };
}

/** 构造真实可观测副作用探针，严禁任何空函数 `() => {}`（P0-09） */
export function createObservableProductionActionHarness() {
  const actions = createActionsStore({
    deliveredWaves: PRODUCTION_DELIVERED_WAVES,
  });
  const shellState = createStandaloneProductionShellState({
    activeView: 'working_copy',
    diffViewMode: 'split',
    ignoreWhitespace: false,
    sidebarVisible: true,
    settingsOpen: false,
    shellNotice: 'initial-notice',
  });

  const effectCounts: Record<string, number> = {
    stageAll: 0,
    unstageAll: 0,
    toggleStageSelected: 0,
    commit: 0,
    operationContinue: 0,
    operationSkip: 0,
    operationAbort: 0,
    openRepo: 0,
    refreshRepo: 0,
    aiGenerate: 0,
    minimizeWindow: 0,
    closeWindow: 0,
    quitApp: 0,
  };

  const effects: ProductionShellActionEffects = {
    onStageAll: () => {
      effectCounts.stageAll += 1;
    },
    onUnstageAll: () => {
      effectCounts.unstageAll += 1;
    },
    onToggleStageSelected: () => {
      effectCounts.toggleStageSelected += 1;
    },
    onCommit: () => {
      effectCounts.commit += 1;
    },
    onOperationContinue: () => {
      effectCounts.operationContinue += 1;
    },
    onOperationSkip: () => {
      effectCounts.operationSkip += 1;
    },
    onOperationAbort: () => {
      effectCounts.operationAbort += 1;
    },
    onOpenRepo: () => {
      effectCounts.openRepo += 1;
    },
    onRefreshRepo: () => {
      effectCounts.refreshRepo += 1;
    },
    onAiGenerate: () => {
      effectCounts.aiGenerate += 1;
    },
    onMinimizeWindow: () => {
      effectCounts.minimizeWindow += 1;
    },
    onCloseWindow: () => {
      effectCounts.closeWindow += 1;
    },
    onQuitApp: () => {
      effectCounts.quitApp += 1;
    },
  };

  const registration = registerProductionShellActions(actions, shellState, effects);

  const fullContext: ActionRuntimeContext = {
    focusScope: 'file_list',
    isTextInputFocused: false,
    hasRepo: true,
    hasSelection: true,
    hasStagedChanges: true,
    hasUnstagedChanges: true,
    hasActiveOperation: true,
    hasUpstream: true,
    isBusy: false,
  };

  return {
    actions,
    shellState,
    effectCounts,
    registration,
    fullContext,
  };
}

/**
 * 行为级生产动作一致性校验器（P0-09）：
 * 不仅核对 ID 集合，还逐一执行动作并验证精确可观察副作用与执行次数 === 1，
 * 能够捕获「空处理器 () => {}」与「两个合法 ID 处理器互换」缺陷。
 */
export async function auditProductionActionObservableBehavior(
  actions: ActionsStore,
  shellState: ReturnType<typeof createStandaloneProductionShellState>,
  effectCounts: Record<string, number>,
  ctx: ActionRuntimeContext,
): Promise<ActionCatalogAuditReport> {
  const errors: string[] = [];

  for (const id of PRODUCTION_NATIVE_MENU_ACTION_IDS) {
    const handler = actions.getHandler(id);
    if (!handler) {
      errors.push(`Missing handler for ${id}`);
      continue;
    }
    const body = Function.prototype.toString.call(handler).replace(/\s+/g, '');
    if (/^(?:async)?(?:\([^)]*\)|[A-Za-z0-9_$]+)=>\{\}$/.test(body) || /^function[^\{]*\{\}$/.test(body)) {
      errors.push(`No-op empty handler detected for action "${id}"`);
    }
  }

  const checkStateAction = async (
    actionId: string,
    verify: (
      before: ReturnType<typeof shellState.snapshot>,
      after: ReturnType<typeof shellState.snapshot>,
    ) => string | null,
  ): Promise<void> => {
    const before = shellState.snapshot();
    const beforeCounts = { ...effectCounts };
    const res = await actions.dispatchAction(actionId, ctx);
    if (!res.executed) {
      errors.push(`Action "${actionId}" failed to execute: ${String(res.reason)}`);
      return;
    }
    const after = shellState.snapshot();
    const mismatch = verify(before, after);
    if (mismatch !== null) {
      errors.push(`Action "${actionId}" observable effect mismatch: ${mismatch}`);
    }
    for (const [key, val] of Object.entries(effectCounts)) {
      if (val !== beforeCounts[key]) {
        errors.push(`Action "${actionId}" unexpectedly fired effect "${key}"`);
      }
    }
  };

  await checkStateAction('view.working_copy', (_b, a) =>
    a.activeView === 'working_copy' && a.shellNotice === null
      ? null
      : `expected working_copy & cleared notice, got ${JSON.stringify(a)}`,
  );
  await checkStateAction('app.about', (_b, a) =>
    a.shellNotice !== null && a.shellNotice.includes('Turret')
      ? null
      : `expected about notice containing Turret, got ${String(a.shellNotice)}`,
  );
  await checkStateAction('help.documentation', (_b, a) =>
    a.shellNotice !== null && a.shellNotice.includes('PROJECT_SPEC')
      ? null
      : `expected documentation notice, got ${String(a.shellNotice)}`,
  );
  await checkStateAction('app.settings', (b, a) =>
    a.settingsOpen === !b.settingsOpen && a.sidebarVisible === b.sidebarVisible
      ? null
      : `expected settingsOpen toggle (${String(!b.settingsOpen)}), got ${String(a.settingsOpen)}`,
  );
  await checkStateAction('view.diff_unified', (_b, a) =>
    a.diffViewMode === 'unified'
      ? null
      : `expected diffViewMode="unified", got "${a.diffViewMode}"`,
  );
  await checkStateAction('view.ignore_whitespace', (b, a) =>
    a.ignoreWhitespace === !b.ignoreWhitespace
      ? null
      : `expected ignoreWhitespace toggle (${String(!b.ignoreWhitespace)}), got ${String(a.ignoreWhitespace)}`,
  );
  await checkStateAction('view.toggle_sidebar', (b, a) =>
    a.sidebarVisible === !b.sidebarVisible && a.settingsOpen === b.settingsOpen
      ? null
      : `expected sidebarVisible toggle (${String(!b.sidebarVisible)}), got ${String(a.sidebarVisible)}`,
  );

  const effectMappings: ReadonlyArray<readonly [string, string]> = [
    ['working_copy.stage_all', 'stageAll'],
    ['working_copy.unstage_all', 'unstageAll'],
    ['working_copy.toggle_stage_selected', 'toggleStageSelected'],
    ['repo.commit', 'commit'],
    ['repo.operation_continue', 'operationContinue'],
    ['repo.operation_skip', 'operationSkip'],
    ['repo.operation_abort', 'operationAbort'],
    ['file.open_repo', 'openRepo'],
    ['repo.refresh', 'refreshRepo'],
    ['composer.ai_generate', 'aiGenerate'],
    ['window.minimize', 'minimizeWindow'],
    ['file.close_window', 'closeWindow'],
    ['app.quit', 'quitApp'],
  ];

  for (const [actionId, expectedKey] of effectMappings) {
    const beforeState = shellState.snapshot();
    const beforeCounts = { ...effectCounts };
    const res = await actions.dispatchAction(actionId, ctx);
    if (!res.executed) {
      errors.push(`Action "${actionId}" failed to execute: ${String(res.reason)}`);
      continue;
    }
    const deltaExpected = effectCounts[expectedKey] - beforeCounts[expectedKey];
    if (deltaExpected !== 1) {
      errors.push(
        `Action "${actionId}" expected effect "${expectedKey}" count delta === 1, got ${deltaExpected}`,
      );
    }
    for (const [k, v] of Object.entries(effectCounts)) {
      if (k !== expectedKey && v !== beforeCounts[k]) {
        errors.push(`Action "${actionId}" cross-fired wrong effect "${k}" (possible ID swap)`);
      }
    }
    const afterState = shellState.snapshot();
    if (JSON.stringify(afterState) !== JSON.stringify(beforeState)) {
      errors.push(`Action "${actionId}" unexpectedly mutated unrelated shell state`);
    }
  }

  return {
    valid: errors.length === 0,
    errors,
  };
}

/** 严格校验当前活动仓库布局未遭跨仓污染且三栏比例有效 */
export function assertIsolatedRepoLayout(
  expectedRepoId: string,
  expectedSidebarRatio: number,
  expectedComposerRatio: number,
  actual: LayoutSnapshot,
): void {
  if (actual.repoId !== expectedRepoId) {
    throw new Error(
      `Layout cross-repo leak: expected repoId="${expectedRepoId}", got "${String(actual.repoId)}"`,
    );
  }
  const sum = actual.sidebarRatio + actual.middleRatio + actual.rightRatio;
  if (!Number.isFinite(sum) || Math.abs(sum - 1.0) > 1e-6) {
    throw new Error(`Invalid layout column ratio sum: ${String(sum)}`);
  }
  if (Math.abs(actual.sidebarRatio - expectedSidebarRatio) > 1e-3) {
    throw new Error(
      `Layout cross-repo sidebarRatio contamination: expected ${expectedSidebarRatio}, got ${actual.sidebarRatio}`,
    );
  }
  if (Math.abs(actual.workingCopyComposerRatio - expectedComposerRatio) > 1e-3) {
    throw new Error(
      `Layout cross-repo composerRatio contamination: expected ${expectedComposerRatio}, got ${actual.workingCopyComposerRatio}`,
    );
  }
}

/** 严格校验图片对比基准、完整解码字节/尺寸与旧句柄释放完备性（10F P0-10） */
export async function assertImageBasisBytesAndLeaseIntegrity(params: {
  expectedBasis: DiffBasis;
  expectedFormat: string;
  expectedOldSample: RealImageSample;
  expectedNewSample: RealImageSample;
  actualDiff: DiffResponse;
  renderedOldBlob: Blob;
  renderedNewBlob: Blob;
  previousHandlesMustBeReleased: readonly string[];
  sessionState: ImagePreviewSessionState;
}): Promise<void> {
  const {
    expectedBasis,
    expectedFormat,
    expectedOldSample,
    expectedNewSample,
    actualDiff,
    renderedOldBlob,
    renderedNewBlob,
    previousHandlesMustBeReleased,
    sessionState,
  } = params;

  if (actualDiff.basis !== expectedBasis) {
    throw new Error(`Image basis mismatch: expected ${expectedBasis}, got ${actualDiff.basis}`);
  }
  if (actualDiff.imageDiff?.oldSide?.fingerprint !== expectedOldSample.fingerprint) {
    throw new Error(
      `Image oldSide fingerprint mismatch: expected ${expectedOldSample.fingerprint}, got ${String(actualDiff.imageDiff?.oldSide?.fingerprint)}`,
    );
  }
  if (actualDiff.imageDiff?.newSide?.fingerprint !== expectedNewSample.fingerprint) {
    throw new Error(
      `Image newSide fingerprint mismatch: expected ${expectedNewSample.fingerprint}, got ${String(actualDiff.imageDiff?.newSide?.fingerprint)}`,
    );
  }

  const actualOldBytes = new Uint8Array(await renderedOldBlob.arrayBuffer());
  const actualNewBytes = new Uint8Array(await renderedNewBlob.arrayBuffer());
  const oldDims = decodeImageDimensionsFromBytes(expectedFormat, actualOldBytes);
  const newDims = decodeImageDimensionsFromBytes(expectedFormat, actualNewBytes);

  if (oldDims.width !== expectedOldSample.width || oldDims.height !== expectedOldSample.height) {
    throw new Error(
      `Decoded oldSide dimensions mismatch: expected ${expectedOldSample.width}x${expectedOldSample.height}, got ${oldDims.width}x${oldDims.height}`,
    );
  }
  if (newDims.width !== expectedNewSample.width || newDims.height !== expectedNewSample.height) {
    throw new Error(
      `Decoded newSide dimensions mismatch: expected ${expectedNewSample.width}x${expectedNewSample.height}, got ${newDims.width}x${newDims.height}`,
    );
  }
  if (!bytesEqual(actualOldBytes, expectedOldSample.bytes)) {
    throw new Error('Decoded oldSide raw bytes do not match expected source bytes');
  }
  if (!bytesEqual(actualNewBytes, expectedNewSample.bytes)) {
    throw new Error('Decoded newSide raw bytes do not match expected source bytes');
  }

  for (const prevHandle of previousHandlesMustBeReleased) {
    if (sessionState.activeHandles.includes(prevHandle)) {
      throw new Error(`Leaked active image preview handle after switch: ${prevHandle}`);
    }
    if (!sessionState.releasedHandles.includes(prevHandle)) {
      throw new Error(`Previous image preview handle was never released: ${prevHandle}`);
    }
  }
}

/** 递归收集目录下指定后缀的源码文件路径 */
export function collectSourceFiles(dir: string, extensions: readonly string[]): string[] {
  const files: string[] = [];
  if (!fs.existsSync(dir)) {
    return files;
  }
  const walk = (current: string): void => {
    for (const entry of fs.readdirSync(current, { withFileTypes: true })) {
      if (entry.name === 'node_modules' || entry.name === 'dist') {
        continue;
      }
      const fullPath = path.join(current, entry.name);
      if (entry.isDirectory()) {
        walk(fullPath);
      } else if (entry.isFile() && extensions.some((ext) => entry.name.endsWith(ext))) {
        files.push(fullPath);
      }
    }
  };
  walk(dir);
  return files;
}

// ── 客户端真实挂载（Svelte 5 mount + Custom Renderer）无 DOM 内存宿主 ──

export interface TestFragmentNode {
  kind: 'fragment';
  parent: TestParentNode | null;
  children: TestChildNode[];
}

export interface TestElementNode {
  kind: 'element';
  nodeType: 1;
  tag: string;
  tagName: string;
  nodeName: string;
  parent: TestParentNode | null;
  children: TestChildNode[];
  attributes: Map<string, string>;
  listeners: Map<string, Set<(...args: unknown[]) => unknown>>;
  dataset: Record<string, string>;
  value: string;
  defaultValue: string;
  checked: boolean;
  defaultChecked: boolean;
  readOnly: boolean;
  disabled: boolean;
  scrollTop: number;
  scrollHeight: number;
  clientHeight: number;
  clientWidth: number;
  offsetHeight: number;
  offsetWidth: number;
  naturalWidth: number;
  naturalHeight: number;
  complete: boolean;
  isContentEditable: boolean;
  style: Record<string, string>;
  readonly ownerDocument: unknown;
  getAttribute(name: string): string | null;
  setAttribute(name: string, val: string): void;
  removeAttribute(name: string): void;
  hasAttribute(name: string): boolean;
  addEventListener(type: string, handler: (...args: unknown[]) => unknown): void;
  removeEventListener(type: string, handler: (...args: unknown[]) => unknown): void;
  getBoundingClientRect(): {
    left: number;
    top: number;
    right: number;
    bottom: number;
    width: number;
    height: number;
  };
  closest(selector: string): TestElementNode | null;
  querySelector(selector: string): TestElementNode | null;
  querySelectorAll(selector: string): TestElementNode[];
  focus(): void;
  blur(): void;
  decode(): Promise<void>;
}

export interface TestTextNode {
  kind: 'text';
  parent: TestParentNode | null;
  text: string;
}

export interface TestCommentNode {
  kind: 'comment';
  parent: TestParentNode | null;
  text: string;
}

export type TestParentNode = TestFragmentNode | TestElementNode;
export type TestChildNode = TestElementNode | TestTextNode | TestCommentNode;
export type TestNode = TestFragmentNode | TestChildNode;

const CUSTOM_RENDERER_SPEC = '__turret_ui_test_custom_renderer__';

function matchesSimpleSelector(el: TestElementNode, selector: string): boolean {
  const parts = selector
    .split(',')
    .map((s) => s.trim())
    .filter((s) => s.length > 0);
  for (const part of parts) {
    const attrEq = /^\[([A-Za-z0-9_-]+)=["']?([^"'\]]+)["']?\]$/.exec(part);
    if (attrEq) {
      if (el.attributes.get(attrEq[1]) === attrEq[2]) {
        return true;
      }
      continue;
    }
    const attrExists = /^\[([A-Za-z0-9_-]+)\]$/.exec(part);
    if (attrExists) {
      if (el.attributes.has(attrExists[1])) {
        return true;
      }
      continue;
    }
    if (part.startsWith('.')) {
      const cls = el.attributes.get('class') ?? '';
      if (cls.split(/\s+/).includes(part.slice(1))) {
        return true;
      }
      continue;
    }
    if (part.startsWith('#')) {
      if (el.attributes.get('id') === part.slice(1)) {
        return true;
      }
      continue;
    }
    if (el.tag.toLowerCase() === part.toLowerCase()) {
      return true;
    }
  }
  return false;
}

/** 轻量内存 DOM 元素构造器家族（供 App.svelte / FileList.svelte 的 instanceof 检测在 Node 宿主正常执行） */
class MockDomElement {}
class MockHtmlElement extends MockDomElement {}
class MockHtmlInputElement extends MockHtmlElement {}
class MockHtmlTextAreaElement extends MockHtmlElement {}

/** 创建支持 `<svelte:window>`、表单绑定与 `img.decode()` 的 Svelte 5 内存客户端宿主 */
export function createInMemorySvelteRenderer(options?: {
  onImgDecode?: (el: TestElementNode) => Promise<{ width: number; height: number }>;
}) {
  const windowListeners = new Map<string, Set<(...args: unknown[]) => unknown>>();
  let activeElement: TestElementNode | null = null;
  let installedDocument: unknown = null;

  function makeElement(name: string): TestElementNode {
    const lowerTag = name.toLowerCase();
    const proto =
      lowerTag === 'input'
        ? MockHtmlInputElement.prototype
        : lowerTag === 'textarea'
          ? MockHtmlTextAreaElement.prototype
          : MockHtmlElement.prototype;
    const el: TestElementNode = Object.assign(Object.create(proto) as TestElementNode, {
      kind: 'element' as const,
      nodeType: 1 as const,
      tag: name,
      tagName: name.toUpperCase(),
      nodeName: name.toUpperCase(),
      parent: null,
      children: [],
      attributes: new Map<string, string>(),
      listeners: new Map<string, Set<(...args: unknown[]) => unknown>>(),
      dataset: {} as Record<string, string>,
      value: '',
      defaultValue: '',
      checked: false,
      defaultChecked: false,
      readOnly: false,
      disabled: false,
      scrollTop: 0,
      scrollHeight: 400,
      clientHeight: 400,
      clientWidth: 1280,
      offsetHeight: 400,
      offsetWidth: 1280,
      naturalWidth: 0,
      naturalHeight: 0,
      complete: false,
      isContentEditable: false,
      style: {} as Record<string, string>,
      get ownerDocument(): unknown {
        return installedDocument;
      },
      getAttribute(attrName: string): string | null {
        return el.attributes.get(attrName) ?? null;
      },
      setAttribute(attrName: string, val: string): void {
        el.attributes.set(attrName, val);
      },
      removeAttribute(attrName: string): void {
        el.attributes.delete(attrName);
      },
      hasAttribute(attrName: string): boolean {
        return el.attributes.has(attrName);
      },
      addEventListener(type: string, handler: (...args: unknown[]) => unknown): void {
        let set = el.listeners.get(type);
        if (!set) {
          set = new Set();
          el.listeners.set(type, set);
        }
        set.add(handler);
      },
      removeEventListener(type: string, handler: (...args: unknown[]) => unknown): void {
        el.listeners.get(type)?.delete(handler);
      },
      getBoundingClientRect() {
        return {
          left: 0,
          top: 0,
          right: el.clientWidth,
          bottom: el.clientHeight,
          width: el.clientWidth,
          height: el.clientHeight,
        };
      },
      closest(selector: string): TestElementNode | null {
        let cur: TestParentNode | null = el;
        while (cur !== null) {
          if (cur.kind === 'element' && matchesSimpleSelector(cur, selector)) {
            return cur;
          }
          cur = cur.parent;
        }
        return null;
      },
      querySelector(selector: string): TestElementNode | null {
        return el.querySelectorAll(selector)[0] ?? null;
      },
      querySelectorAll(selector: string): TestElementNode[] {
        const matched: TestElementNode[] = [];
        const walk = (parent: TestParentNode): void => {
          for (const child of parent.children) {
            if (child.kind !== 'element') {
              continue;
            }
            if (matchesSimpleSelector(child, selector)) {
              matched.push(child);
            }
            walk(child);
          }
        };
        walk(el);
        return matched;
      },
      focus(): void {
        activeElement = el;
      },
      blur(): void {
        if (activeElement === el) {
          activeElement = null;
        }
      },
      async decode(): Promise<void> {
        if (options?.onImgDecode) {
          const dims = await options.onImgDecode(el);
          el.naturalWidth = dims.width;
          el.naturalHeight = dims.height;
          el.complete = true;
          return;
        }
        if (el.naturalWidth <= 0 || el.naturalHeight <= 0) {
          throw new Error('Image decode failed: zero natural dimensions');
        }
        el.complete = true;
      },
    });
    return el;
  }

  const renderer = createRenderer<{
    fragment: TestFragmentNode;
    element: TestElementNode;
    text: TestTextNode;
    comment: TestCommentNode;
  }>({
    createFragment(): TestFragmentNode {
      return { kind: 'fragment', parent: null, children: [] };
    },
    createElement(name: string): TestElementNode {
      return makeElement(name);
    },
    createText(data: string): TestTextNode {
      return { kind: 'text', parent: null, text: data };
    },
    createComment(data: string): TestCommentNode {
      return { kind: 'comment', parent: null, text: data };
    },
    getNodeType(node: TestNode): NodeType {
      return node.kind;
    },
    getText(node: TestTextNode | TestCommentNode): string | null {
      return node.text;
    },
    getAttribute(element: TestElementNode, name: string): string | null {
      return element.attributes.get(name) ?? null;
    },
    setAttribute(element: TestElementNode, key: string, value: unknown): void {
      if (key === 'value') {
        element.value = value === null || value === undefined ? '' : String(value);
      } else if (key === 'defaultValue') {
        element.defaultValue = value === null || value === undefined ? '' : String(value);
      } else if (key === 'checked') {
        element.checked = Boolean(value);
      } else if (key === 'defaultChecked') {
        element.defaultChecked = Boolean(value);
      } else if (key === 'disabled') {
        element.disabled = Boolean(value);
      } else if (key === 'readonly' || key === 'readOnly') {
        element.readOnly = Boolean(value);
      }
      if (
        value === null ||
        value === undefined ||
        ((key === 'disabled' || key === 'checked' || key === 'readonly' || key === 'readOnly') &&
          value === false)
      ) {
        element.attributes.delete(key);
        return;
      }
      element.attributes.set(key, String(value));
    },
    removeAttribute(element: TestElementNode, name: string): void {
      element.attributes.delete(name);
    },
    hasAttribute(element: TestElementNode, name: string): boolean {
      return element.attributes.has(name);
    },
    setText(node: TestTextNode, text: string): void {
      node.text = text;
    },
    getFirstChild(parent: TestParentNode): TestNode | null {
      return parent.children[0] ?? null;
    },
    getLastChild(parent: TestParentNode): TestNode | null {
      return parent.children[parent.children.length - 1] ?? null;
    },
    getNextSibling(node: TestChildNode): TestNode | null {
      const parent = node.parent;
      if (parent === null) {
        return null;
      }
      const idx = parent.children.indexOf(node);
      return idx >= 0 && idx + 1 < parent.children.length ? parent.children[idx + 1] : null;
    },
    insert(parent: TestParentNode, node: TestNode, anchor: TestChildNode | null): void {
      const items: TestChildNode[] =
        node.kind === 'fragment' ? node.children.splice(0, node.children.length) : [node];
      for (const item of items) {
        if (item.parent !== null) {
          const oldIdx = item.parent.children.indexOf(item);
          if (oldIdx >= 0) {
            item.parent.children.splice(oldIdx, 1);
          }
        }
        item.parent = parent;
      }
      if (anchor === null) {
        parent.children.push(...items);
        return;
      }
      const anchorIdx = parent.children.indexOf(anchor);
      if (anchorIdx >= 0) {
        parent.children.splice(anchorIdx, 0, ...items);
      } else {
        parent.children.push(...items);
      }
    },
    remove(node: TestChildNode): void {
      const parent = node.parent;
      if (parent === null) {
        return;
      }
      const idx = parent.children.indexOf(node);
      if (idx >= 0) {
        parent.children.splice(idx, 1);
      }
      node.parent = null;
    },
    getParent(node: TestChildNode): TestNode | null {
      return node.parent;
    },
    addEventListener(
      target: TestElementNode,
      type: string,
      handler: (...args: unknown[]) => unknown,
    ): void {
      // `<svelte:window>` 在 customRenderer 下 target 为 undefined，路由到受控窗口监听表
      if (!target || typeof target !== 'object' || !(target.listeners instanceof Map)) {
        let set = windowListeners.get(type);
        if (!set) {
          set = new Set();
          windowListeners.set(type, set);
        }
        set.add(handler);
        return;
      }
      target.addEventListener(type, handler);
    },
    removeEventListener(
      target: TestElementNode,
      type: string,
      handler: (...args: unknown[]) => unknown,
    ): void {
      if (!target || typeof target !== 'object' || !(target.listeners instanceof Map)) {
        windowListeners.get(type)?.delete(handler);
        return;
      }
      target.removeEventListener(type, handler);
    },
  });

  function findByTestId(root: TestParentNode, testId: string): TestElementNode | null {
    for (const child of root.children) {
      if (child.kind !== 'element') {
        continue;
      }
      if (child.attributes.get('data-testid') === testId) {
        return child;
      }
      const nested = findByTestId(child, testId);
      if (nested !== null) {
        return nested;
      }
    }
    return null;
  }

  function findAllByTestId(root: TestParentNode, testId: string): TestElementNode[] {
    const results: TestElementNode[] = [];
    const walk = (parent: TestParentNode): void => {
      for (const child of parent.children) {
        if (child.kind !== 'element') {
          continue;
        }
        if (child.attributes.get('data-testid') === testId) {
          results.push(child);
        }
        walk(child);
      }
    };
    walk(root);
    return results;
  }

  function getTextContent(node: TestNode): string {
    if (node.kind === 'text') {
      return node.text;
    }
    if (node.kind === 'comment') {
      return '';
    }
    return node.children.map((child) => getTextContent(child)).join('');
  }

  function dispatchEvent(
    el: TestElementNode,
    type: string,
    extraEvent?: Record<string, unknown>,
  ): void {
    const handlers = el.listeners.get(type);
    if (!handlers || handlers.size === 0) {
      throw new Error(
        `Expected "${type}" listener on element data-testid="${el.attributes.get('data-testid') ?? el.tag}"`,
      );
    }
    const eventObj = {
      type,
      target: el,
      currentTarget: el,
      preventDefault: () => {},
      stopPropagation: () => {},
      ...extraEvent,
    };
    for (const handler of [...handlers]) {
      handler(eventObj);
    }
    flushSync();
  }

  function dispatchWindowEvent(type: string, event: unknown): void {
    const handlers = windowListeners.get(type);
    if (!handlers || handlers.size === 0) {
      throw new Error(`Expected window "${type}" listener to be registered`);
    }
    for (const handler of [...handlers]) {
      handler(event);
    }
    flushSync();
  }

  function setActiveElement(el: TestElementNode | null): void {
    activeElement = el;
  }

  function installDomGlobals(): () => void {
    const saved = new Map<string, { existed: boolean; value: unknown }>();
    const setGlobal = (name: string, val: unknown): void => {
      saved.set(name, { existed: name in globalThis, value: Reflect.get(globalThis, name) });
      Object.defineProperty(globalThis, name, {
        configurable: true,
        writable: true,
        value: val,
      });
    };

    const docElement = makeElement('html');
    const mockDocument = {
      get activeElement() {
        return activeElement;
      },
      hasFocus: () => true,
      documentElement: docElement,
      body: makeElement('body'),
      defaultView: null as unknown,
      createElement: (tag: string) => makeElement(tag),
      addEventListener() {},
      removeEventListener() {},
    };

    const mockWindow = {
      innerWidth: 1280,
      innerHeight: 800,
      devicePixelRatio: 1,
      document: mockDocument,
      addEventListener(type: string, handler: (...args: unknown[]) => unknown) {
        let set = windowListeners.get(type);
        if (!set) {
          set = new Set();
          windowListeners.set(type, set);
        }
        set.add(handler);
      },
      removeEventListener(type: string, handler: (...args: unknown[]) => unknown) {
        windowListeners.get(type)?.delete(handler);
      },
      matchMedia() {
        return {
          matches: false,
          addEventListener() {},
          removeEventListener() {},
        };
      },
      getComputedStyle() {
        return {
          getPropertyValue: () => '',
        };
      },
      requestAnimationFrame(cb: (ts: number) => void) {
        return setTimeout(() => cb(Date.now()), 0);
      },
      cancelAnimationFrame(id: ReturnType<typeof setTimeout>) {
        clearTimeout(id);
      },
      setTimeout,
      clearTimeout,
    };
    mockDocument.defaultView = mockWindow;
    installedDocument = mockDocument;

    class MockResizeObserver {
      observe() {}
      unobserve() {}
      disconnect() {}
    }

    setGlobal('window', mockWindow);
    setGlobal('document', mockDocument);
    setGlobal('navigator', {
      platform: 'MacIntel',
      userAgent: 'Mozilla/5.0 (Macintosh; Intel Mac OS X 14_0)',
    });
    setGlobal('ResizeObserver', MockResizeObserver);
    setGlobal('Element', MockDomElement);
    setGlobal('HTMLElement', MockHtmlElement);
    setGlobal('HTMLInputElement', MockHtmlInputElement);
    setGlobal('HTMLTextAreaElement', MockHtmlTextAreaElement);

    return () => {
      installedDocument = null;
      for (const [name, entry] of saved.entries()) {
        if (entry.existed) {
          Object.defineProperty(globalThis, name, {
            configurable: true,
            writable: true,
            value: entry.value,
          });
        } else {
          Reflect.deleteProperty(globalThis, name);
        }
      }
    };
  }

  return {
    renderer,
    createHostRoot: () => renderer.createElement('div'),
    findByTestId,
    findAllByTestId,
    getTextContent,
    dispatchEvent,
    dispatchWindowEvent,
    setActiveElement,
    installDomGlobals,
  };
}

function advancePastQuotedString(source: string, quoteIndex: number): number {
  const quote = source[quoteIndex];
  let idx = quoteIndex + 1;
  while (idx < source.length) {
    const ch = source[idx];
    if (ch === '\\') {
      idx += 2;
      continue;
    }
    if (ch === quote) {
      return idx + 1;
    }
    idx += 1;
  }
  throw new Error('Unterminated string literal in compiled Svelte output');
}

function rewriteCompiledClientModuleToFactory(compiledJs: string): string {
  let cursor = 0;
  const len = compiledJs.length;
  const prelude: string[] = [];

  while (cursor < len) {
    while (cursor < len && /\s/.test(compiledJs[cursor])) {
      cursor += 1;
    }
    if (compiledJs.startsWith('//', cursor)) {
      const nl = compiledJs.indexOf('\n', cursor);
      cursor = nl < 0 ? len : nl + 1;
      continue;
    }
    if (compiledJs.startsWith('/*', cursor)) {
      const end = compiledJs.indexOf('*/', cursor + 2);
      cursor = end < 0 ? len : end + 2;
      continue;
    }
    if (!/^import(?:\s|['"{*])/.test(compiledJs.slice(cursor, cursor + 8))) {
      break;
    }

    let scan = cursor + 'import'.length;
    let stmtEnd = -1;
    while (scan < len) {
      const ch = compiledJs[scan];
      if (ch === "'" || ch === '"') {
        scan = advancePastQuotedString(compiledJs, scan);
        while (scan < len && (compiledJs[scan] === ' ' || compiledJs[scan] === '\t')) {
          scan += 1;
        }
        if (compiledJs[scan] === ';') {
          scan += 1;
        }
        stmtEnd = scan;
        break;
      }
      if (compiledJs.startsWith('//', scan)) {
        const nl = compiledJs.indexOf('\n', scan);
        scan = nl < 0 ? len : nl + 1;
        continue;
      }
      if (compiledJs.startsWith('/*', scan)) {
        const end = compiledJs.indexOf('*/', scan + 2);
        scan = end < 0 ? len : end + 2;
        continue;
      }
      scan += 1;
    }
    if (stmtEnd < 0) {
      throw new Error('Unexpected unterminated import statement in compiled Svelte output');
    }

    const stmt = compiledJs
      .slice(cursor, stmtEnd)
      .replace(/;+\s*$/, '')
      .trim();
    cursor = stmtEnd;

    if (/^import\s+['"]([^'"]+)['"]$/.test(stmt)) {
      continue;
    }

    const nsMatch = /^import\s+\*\s+as\s+([A-Za-z0-9_$]+)\s+from\s+['"]([^'"]+)['"]$/.exec(stmt);
    if (nsMatch) {
      prelude.push(`const ${nsMatch[1]} = __require(${JSON.stringify(nsMatch[2])});`);
      continue;
    }

    const mixedMatch =
      /^import\s+([A-Za-z0-9_$]+)\s*,\s*\{([\s\S]*?)\}\s*from\s+['"]([^'"]+)['"]$/.exec(stmt);
    if (mixedMatch) {
      const bindings = mixedMatch[2]
        .split(',')
        .map((part) => part.trim())
        .filter((part) => part.length > 0)
        .map((part) => part.replace(/\s+as\s+/, ': '))
        .join(', ');
      prelude.push(
        `const ${mixedMatch[1]} = __require(${JSON.stringify(mixedMatch[3])}).default;`,
      );
      if (bindings.length > 0) {
        prelude.push(`const { ${bindings} } = __require(${JSON.stringify(mixedMatch[3])});`);
      }
      continue;
    }

    const namedMatch = /^import\s*\{([\s\S]*?)\}\s*from\s+['"]([^'"]+)['"]$/.exec(stmt);
    if (namedMatch) {
      const bindings = namedMatch[1]
        .split(',')
        .map((part) => part.trim())
        .filter((part) => part.length > 0)
        .map((part) => part.replace(/\s+as\s+/, ': '))
        .join(', ');
      if (bindings.length > 0) {
        prelude.push(`const { ${bindings} } = __require(${JSON.stringify(namedMatch[2])});`);
      }
      continue;
    }

    const defaultMatch = /^import\s+([A-Za-z0-9_$]+)\s+from\s+['"]([^'"]+)['"]$/.exec(stmt);
    if (defaultMatch) {
      prelude.push(
        `const ${defaultMatch[1]} = __require(${JSON.stringify(defaultMatch[2])}).default;`,
      );
      continue;
    }

    throw new Error(`Unsupported import statement in compiled Svelte output: ${stmt}`);
  }

  let body = compiledJs.slice(cursor);
  // 移除 `<script module>` 中的命名重导出与 export 关键字（命名导出已由 Vitest 模块合并提供）
  body = body.replace(/^export\s+\*\s+(?:as\s+[A-Za-z0-9_$]+\s+)?from\s+['"][^'"]+['"]\s*;?/gm, '');
  body = body.replace(/^export\s*\{[\s\S]*?\}\s*(?:from\s+['"][^'"]+['"])?\s*;?/gm, '');
  body = body.replace(/^export\s+((?:async\s+)?function|const|let|var|class)\b/gm, '$1');

  const defaultFnRe = /^export\s+default\s+function\s+([A-Za-z0-9_$]+)\b/m;
  const defaultFnMatch = defaultFnRe.exec(body);
  if (defaultFnMatch) {
    body = body.replace(defaultFnRe, 'function $1');
    return `'use strict';\n${prelude.join('\n')}\n${body}\nreturn ${defaultFnMatch[1]};`;
  }
  const defaultExportRe = /^export\s+default\s+([A-Za-z0-9_$]+)\s*;?/m;
  if (!defaultExportRe.test(body)) {
    throw new Error('Expected "export default <Component>;" in compiled Svelte output');
  }
  body = body.replace(defaultExportRe, 'return $1;');
  return `'use strict';\n${prelude.join('\n')}\n${body}`;
}

const STATIC_SVELTE_MODULE_MAP: Readonly<Record<string, object>> = {
  'src/App.svelte': AppModule,
  'src/components/sidebar/Sidebar.svelte': SidebarModule,
  'src/components/toolbar/Toolbar.svelte': ToolbarModule,
  'src/components/toolbar/Activity.svelte': ActivityModule,
  'src/components/working-copy/WorkingCopySplit.svelte': WorkingCopySplitModule,
  'src/components/working-copy/StatusBanner.svelte': StatusBannerModule,
  'src/components/working-copy/AiControls.svelte': AiControlsModule,
  'src/components/working-copy/Composer.svelte': ComposerModule,
  'src/components/working-copy/FileList.svelte': FileListModule,
  'src/components/diff-viewer/DiffViewer.svelte': DiffViewerModule,
  'src/components/diff-viewer/UnifiedDiff.svelte': UnifiedDiffModule,
  'src/components/diff-viewer/ImageDiff.svelte': ImageDiffModule,
  'src/components/diff-viewer/MetadataDiff.svelte': MetadataDiffModule,
  'src/components/settings/AiSettings.svelte': AiSettingsModule,
  'src/components/settings/GeneralSettings.svelte': GeneralSettingsModule,
};

/**
 * 递归编译真实生产 `.svelte` 组件及其全部子组件为 Svelte 5 客户端组件，支持绑定自定义渲染器真实挂载（10F P0-09 / P0-10）
 */
export async function compileClientSvelteComponent<
  TProps extends Record<string, unknown> = Record<string, unknown>,
>(
  relPathFromRepoRoot: string,
  renderer: ReturnType<typeof createInMemorySvelteRenderer>['renderer'],
): Promise<Component<TProps, Record<string, never>>> {
  const svelteInternalClientUrl = pathToFileURL(
    fs.realpathSync(path.resolve(REPO_ROOT, 'node_modules/svelte/src/internal/client/index.js')),
  ).href;
  const svelteInternalClient: unknown = await import(svelteInternalClientUrl);
  const cache = new Map<string, object>();

  const sharedDeps: Record<string, unknown> = {
    [CUSTOM_RENDERER_SPEC]: { default: renderer },
    'svelte/internal/client': svelteInternalClient,
    svelte: svelteClientRuntime,
    '$lib/actions': actionsLibModule,
    '$lib/ipc': ipcLibModule,
    '$stores/actions.svelte': actionsStoreModule,
    '$stores/draft.svelte': draftStoreModule,
    '$stores/focus.svelte': focusStoreModule,
    '$stores/layout.svelte': layoutStoreModule,
    '$stores/repo.svelte': repoStoreModule,
    '$stores/settings.svelte': settingsStoreModule,
    '@tanstack/svelte-virtual': TanstackVirtualModule,
  };

  function compileRecursive(relPath: string): object {
    const normalizedRel = relPath.split(path.sep).join('/');
    const cached = cache.get(normalizedRel);
    if (cached !== undefined) {
      return cached;
    }

    const absPath = path.join(REPO_ROOT, normalizedRel);
    const source = fs.readFileSync(absPath, 'utf8');
    const compiled = compile(source, {
      filename: path.basename(normalizedRel),
      generate: 'client',
      dev: false,
      discloseVersion: false,
      experimental: {
        customRenderer: CUSTOM_RENDERER_SPEC,
      },
    });

    const factory = new Function(
      '__require',
      rewriteCompiledClientModuleToFactory(compiled.js.code),
    ) as (req: (spec: string) => unknown) => unknown;

    const componentFn: unknown = factory((spec) => {
      if (Object.prototype.hasOwnProperty.call(sharedDeps, spec)) {
        return sharedDeps[spec];
      }
      if (spec.startsWith('./') || spec.startsWith('../')) {
        const resolvedAbs = path.resolve(path.dirname(absPath), spec);
        const resolvedRel = path.relative(REPO_ROOT, resolvedAbs).split(path.sep).join('/');
        if (resolvedRel.endsWith('.svelte')) {
          return compileRecursive(resolvedRel);
        }
        if (resolvedRel === 'src/components/diff-viewer/shiki.worker') {
          return shikiWorkerModule;
        }
      }
      throw new Error(`Missing test dependency "${spec}" while compiling "${normalizedRel}"`);
    });

    if (typeof componentFn !== 'function') {
      throw new Error(`Expected compiled client component default export for "${normalizedRel}"`);
    }

    const staticNamed = STATIC_SVELTE_MODULE_MAP[normalizedRel] ?? {};
    const mergedModule: object = {
      ...staticNamed,
      default: componentFn,
    };
    cache.set(normalizedRel, mergedModule);
    return mergedModule;
  }

  const rootMod = compileRecursive(relPathFromRepoRoot);
  const defaultExport: unknown = Reflect.get(rootMod, 'default');
  return defaultExport as Component<TProps, Record<string, never>>;
}
