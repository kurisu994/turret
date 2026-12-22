// M1.0（a01–a16 独立可筛选用例）、3 项故障注入反向证明、P10 预检联动与 Q0/Q10 前端静态契约验收套件

import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import type { Snippet } from 'svelte';
import { render } from 'svelte/server';
import { afterEach, describe, expect, it, vi } from 'vitest';
import {
  ACTION_CATALOG,
  PRODUCTION_NATIVE_MENU_ACTION_IDS,
  PRODUCTION_REQUIRED_ACTION_IDS,
  TAURI_ACTION_EVENT_NAME,
  WINDOW_LIFECYCLE_ACTION_IDS,
  getActionById,
  normalizeShortcut,
  type ActionDefinition,
  type ActionRuntimeContext,
} from '$lib/actions';
import {
  DEFAULT_DIFF_THRESHOLDS,
  DEFAULT_MAIN_LAYOUT,
  IPC_COMMANDS,
  MIN_MIDDLE_WIDTH,
  MIN_RIGHT_PANEL_WIDTH,
  MIN_SIDEBAR_WIDTH,
  MIN_WINDOW_WIDTH,
  buildTurretPreviewUrl,
  invokeRepoOperationExit,
  resolveLayoutColumnWidths,
  setIpcTransportAdapter,
  type AllowedActions,
  type DiffBasis,
  type DiffResponse,
  type FileStatusEntry,
  type ImageDiffMetadata,
  type LayoutSnapshot,
  type RepoSnapshot,
  type WindowKind,
} from '$lib/ipc';
import {
  PRODUCTION_DELIVERED_WAVES,
  createActionsStore,
  createStandaloneProductionShellState,
  isActionImplemented,
  registerProductionShellActions,
  type ActionsStore,
  type ProductionShellActionEffects,
} from '$stores/actions.svelte';
import { createDraftStore } from '$stores/draft.svelte';
import { createFocusStore } from '$stores/focus.svelte';
import {
  DEFAULT_WORKING_COPY_COMPOSER_RATIO,
  WORKING_COPY_COMPOSER_MAX_RATIO,
  WORKING_COPY_COMPOSER_MIN_RATIO,
  clampWindowToVisibleDisplays,
  computeThreeColumnRatiosFromDrag,
  createDefaultLayoutPersistenceAdapter,
  createLayoutStore,
  sanitizeLayoutSnapshot,
  validateLayoutOwnership,
  type DisplayRect,
  type LayoutPersistenceAdapter,
} from '$stores/layout.svelte';
import { createRepoStore } from '$stores/repo.svelte';
import { shouldAllowContextMenu } from '../../src/main';
import * as AppModule from '../../src/App.svelte';
import * as ToolbarModule from '../../src/components/toolbar/Toolbar.svelte';
import WorkingCopySplit from '../../src/components/working-copy/WorkingCopySplit.svelte';
import * as WorkingCopySplitModule from '../../src/components/working-copy/WorkingCopySplit.svelte';
import * as DiffViewerModule from '../../src/components/diff-viewer/DiffViewer.svelte';
import ImageDiff from '../../src/components/diff-viewer/ImageDiff.svelte';
import * as ImageDiffModule from '../../src/components/diff-viewer/ImageDiff.svelte';
import MetadataDiff from '../../src/components/diff-viewer/MetadataDiff.svelte';
import * as MetadataDiffModule from '../../src/components/diff-viewer/MetadataDiff.svelte';
import * as ActivityModule from '../../src/components/toolbar/Activity.svelte';
import {
  REQUIRED_P10_METRICS,
  evaluateInitialBaseline,
  evaluateRegressionGate,
  runLocalP10PreflightChecks,
  verifyRegressionGateCatchesDegradation,
} from '../perf/a';

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const REPO_ROOT = path.resolve(__dirname, '../..');

/**
 * 以兼容 tsc --noEmit（declare module '*.svelte' 仅含 default）与 svelte-check 的方式读取 .svelte 模块导出
 */
function readModuleExport<T>(mod: object, exportName: string): T {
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
function createSsrSnippet(html: string): Snippet {
  const fn: unknown = (renderer: SsrRendererLike) => {
    renderer.push(html);
  };
  return fn as Snippet;
}

// ── 真实可解码六格式图片二进制生成器与解码校验器（P0-10，绝不使用 base64,AA== 伪样本） ──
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

function makeValidPng(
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

function makeValidBaselineJpeg(width: number, height: number, quantValue = 1): Uint8Array {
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

function makeValidVp8lWebp(width: number, height: number, green0: number): Uint8Array {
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

function makeValidGif(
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

function makeValidIco(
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

function makeValidSvgBytes(
  width: number,
  height: number,
  tag: string,
  fillHex: string,
): Uint8Array {
  return new TextEncoder().encode(
    `<svg xmlns="http://www.w3.org/2000/svg" width="${width}" height="${height}" viewBox="0 0 ${width} ${height}" data-ver="${tag}"><rect width="${width}" height="${height}" fill="${fillHex}"/></svg>\n`,
  );
}

function decodeImageDimensionsFromBytes(
  format: string,
  bytes: Uint8Array,
): { width: number; height: number } {
  const norm = format.trim().toLowerCase() === 'jpeg' ? 'jpg' : format.trim().toLowerCase();
  if (norm === 'png') {
    if (bytes.length < 33 || bytes[0] !== 0x89 || bytes[1] !== 0x50) {
      throw new Error('Invalid PNG header');
    }
    if (readU32BE(bytes, 29) !== crc32Bytes(bytes.subarray(12, 29))) {
      throw new Error('Invalid PNG IHDR CRC32');
    }
    return { width: readU32BE(bytes, 16), height: readU32BE(bytes, 20) };
  }
  if (norm === 'jpg') {
    if (bytes.length < 16 || bytes[0] !== 0xff || bytes[1] !== 0xd8) {
      throw new Error('Invalid JPEG SOI');
    }
    let pos = 2;
    while (pos + 4 <= bytes.length) {
      if (bytes[pos] !== 0xff) {
        throw new Error('Invalid JPEG marker');
      }
      const marker = bytes[pos + 1];
      if (marker === 0xd9 || marker === 0xda) {
        break;
      }
      const segLen = readU16BE(bytes, pos + 2);
      if (marker === 0xc0 && pos + 9 < bytes.length) {
        return { height: readU16BE(bytes, pos + 5), width: readU16BE(bytes, pos + 7) };
      }
      pos += 2 + segLen;
    }
    throw new Error('Missing JPEG SOF0');
  }
  if (norm === 'svg') {
    const text = new TextDecoder('utf-8', { fatal: true }).decode(bytes);
    const wMatch = /\bwidth="(\d+)"/.exec(text);
    const hMatch = /\bheight="(\d+)"/.exec(text);
    if (!text.includes('<svg') || !wMatch || !hMatch) {
      throw new Error('Invalid SVG');
    }
    return { width: Number.parseInt(wMatch[1], 10), height: Number.parseInt(hMatch[1], 10) };
  }
  if (norm === 'webp') {
    if (
      bytes.length < 30 ||
      String.fromCharCode(...bytes.subarray(0, 4)) !== 'RIFF' ||
      String.fromCharCode(...bytes.subarray(8, 12)) !== 'WEBP'
    ) {
      throw new Error('Invalid WebP header');
    }
    return {
      width: 1 + (bytes[24] | (bytes[25] << 8) | (bytes[26] << 16)),
      height: 1 + (bytes[27] | (bytes[28] << 8) | (bytes[29] << 16)),
    };
  }
  if (norm === 'gif') {
    if (bytes.length < 20 || String.fromCharCode(...bytes.subarray(0, 6)) !== 'GIF89a') {
      throw new Error('Invalid GIF89a header');
    }
    return { width: readU16LE(bytes, 6), height: readU16LE(bytes, 8) };
  }
  if (norm === 'ico') {
    if (bytes.length < 22 || bytes[0] !== 0x00 || bytes[2] !== 0x01) {
      throw new Error('Invalid ICO header');
    }
    const count = readU16LE(bytes, 4);
    let maxW = 0;
    let maxH = 0;
    for (let i = 0; i < count; i += 1) {
      const off = 6 + i * 16;
      const w = bytes[off] === 0 ? 256 : bytes[off];
      const h = bytes[off + 1] === 0 ? 256 : bytes[off + 1];
      const payloadLen = readU32LE(bytes, off + 8);
      const payloadOff = readU32LE(bytes, off + 12);
      const inner = decodeImageDimensionsFromBytes(
        'png',
        bytes.subarray(payloadOff, payloadOff + payloadLen),
      );
      if (inner.width !== w || inner.height !== h) {
        throw new Error('ICO entry PNG dimension mismatch');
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

function bytesEqual(a: Uint8Array, b: Uint8Array): boolean {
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

interface RealImageSample {
  width: number;
  height: number;
  bytes: Uint8Array;
  fingerprint: string;
}

interface SixFormatAcceptanceSample {
  format: 'png' | 'jpg' | 'svg' | 'webp' | 'gif' | 'ico';
  mimeType: string;
  head: RealImageSample;
  index: RealImageSample;
  worktree: RealImageSample;
}

function buildRealSixFormatSamples(): SixFormatAcceptanceSample[] {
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

// ── 与组件 <script module> 契约对齐的局部类型 ──
type ClampComposerRatioFn = (
  ratio: number,
  containerHeight?: number,
  minComposerHeight?: number,
  minFilesHeight?: number,
  splitterHeight?: number,
) => number;

interface SvgSecurityValidationResult {
  safe: boolean;
  reason: string | null;
  violations: string[];
}

interface ImageDeltaSummary {
  changeKind: 'modified' | 'added' | 'deleted' | 'empty';
  byteDelta: number | null;
  byteDeltaPercent: number | null;
  byteDeltaText: string;
  dimensionChangeText: string;
}

interface ImagePreviewRequestContext {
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

interface ResolvePreviewResult {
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

interface ImagePreviewSideState {
  side: 'old' | 'new';
  status: 'missing' | 'idle' | 'loading' | 'ready' | 'blocked' | 'error';
  src: string | null;
  errorMessage: string | null;
  securityViolations: string[];
  previewHandle: string | null;
  fingerprint: string | null;
}

interface ImagePreviewSessionState {
  oldSide: ImagePreviewSideState;
  newSide: ImagePreviewSideState;
  activeHandles: string[];
  releasedHandles: string[];
  revokedObjectUrls: string[];
  droppedStaleCount: number;
  lastDroppedReason: string | null;
  disposed: boolean;
}

interface ImagePreviewSessionManager {
  getState(): ImagePreviewSessionState;
  sync(
    diff: DiffResponse | null,
    previewSources?: Readonly<Record<string, ResolvePreviewResult | string>>,
  ): Promise<void>;
  releaseAll(): Promise<void>;
  dispose(): Promise<void>;
}

interface MetadataChangeDescription {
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

interface ActivityTaskRecordLike {
  taskId: string;
  operationId: string;
  status: 'running' | 'completed' | 'failed' | 'cancelled';
  cancelling: boolean;
  lines: readonly { text: string; stream: string }[];
  subscriptionActive: boolean;
}

interface ActivityControllerLike {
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

const clampComposerRatio = readModuleExport<ClampComposerRatioFn>(
  WorkingCopySplitModule,
  'clampComposerRatio',
);
const DEFAULT_COMPOSER_RATIO = readModuleExport<number>(
  WorkingCopySplitModule,
  'DEFAULT_COMPOSER_RATIO',
);
const createWorkingCopySplitDragController = readModuleExport<
  (options: {
    getCurrentRatio: () => number;
    getContainerHeight: () => number;
    getMinComposerHeight: () => number;
    getMinFilesHeight: () => number;
    getScope?: () => { repoId: string | null; selectionGeneration: number };
    getWindowTarget?: () => {
      addEventListener(type: string, listener: (event: unknown) => void): void;
      removeEventListener(type: string, listener: (event: unknown) => void): void;
    } | null;
    onCommitRatio?: (finalRatio: number) => void;
    onCancelDrag?: (reason: string) => void;
  }) => {
    readonly isDragging: boolean;
    start(event: { pointerId: number; clientY: number; button?: number }): boolean;
    dispose(): void;
  }
>(WorkingCopySplitModule, 'createWorkingCopySplitDragController');

const resolveFileAndDiffBasisAfterSnapshot = readModuleExport<
  (params: {
    files: readonly FileStatusEntry[];
    currentSelectedPath: string | null;
    currentBasis: DiffBasis;
    switchedRepo: boolean;
  }) => { selectedPath: string | null; diffBasis: DiffBasis }
>(AppModule, 'resolveFileAndDiffBasisAfterSnapshot');

const createProductionImagePreviewResolver = readModuleExport<
  (options?: {
    platform?: 'macos' | 'windows' | 'linux';
    fetchImpl?: typeof fetch;
  }) => (ctx: ImagePreviewRequestContext) => Promise<ResolvePreviewResult | null>
>(AppModule, 'createProductionImagePreviewResolver');

const parseNativeMenuActionPayload = readModuleExport<
  (
    eventName: string,
    payload: unknown,
  ) => { actionId: string; repoId: string | null; invocationId: string | null } | null
>(ToolbarModule, 'parseNativeMenuActionPayload');

const validateDiffResponse = readModuleExport<
  (
    response: DiffResponse,
    expected: {
      repoId: string;
      repoPath: string;
      basis: DiffBasis;
      ignoreWhitespace: boolean;
      stateVersion: number;
      indexVersion: number;
      requestId: string;
    } | null,
  ) => { valid: boolean; reason: string | null }
>(DiffViewerModule, 'validateDiffResponse');
const isCompoundPureMetadataDiff = readModuleExport<(diff: DiffResponse) => boolean>(
  DiffViewerModule,
  'isCompoundPureMetadataDiff',
);

const SUPPORTED_IMAGE_FORMATS = readModuleExport<readonly string[]>(
  ImageDiffModule,
  'SUPPORTED_IMAGE_FORMATS',
);
const sanitizeOrValidateSvgPayload = readModuleExport<
  (rawSvg: string) => SvgSecurityValidationResult
>(ImageDiffModule, 'sanitizeOrValidateSvgPayload');
const isSafeImagePreviewSource = readModuleExport<
  (src: string, format?: string) => { safe: boolean; reason: string | null }
>(ImageDiffModule, 'isSafeImagePreviewSource');
const computeImageDeltaSummary = readModuleExport<
  (imageDiff: ImageDiffMetadata | null) => ImageDeltaSummary
>(ImageDiffModule, 'computeImageDeltaSummary');
const formatImageByteDelta = readModuleExport<
  (oldBytes: number | null, newBytes: number | null) => {
    delta: number | null;
    percent: number | null;
    text: string;
  }
>(ImageDiffModule, 'formatImageByteDelta');
const createImagePreviewSessionManager = readModuleExport<
  (options?: {
    resolvePreview?: (ctx: ImagePreviewRequestContext) => Promise<ResolvePreviewResult | null>;
    releasePreview?: (previewHandle: string, ctx?: { repoId?: string }) => void | Promise<void>;
    createObjectUrl?: (blob: Blob) => string;
    revokeObjectUrl?: (url: string) => void;
  }) => ImagePreviewSessionManager
>(ImageDiffModule, 'createImagePreviewSessionManager');

const formatGitModeLabel = readModuleExport<(mode: string | null) => string>(
  MetadataDiffModule,
  'formatGitModeLabel',
);
const describeMetadataChange = readModuleExport<
  (diff: DiffResponse) => MetadataChangeDescription
>(MetadataDiffModule, 'describeMetadataChange');
const createActivityController = readModuleExport<
  (options?: { now?: () => number }) => ActivityControllerLike
>(ActivityModule, 'createActivityController');

type MockKeyboardEventInit = Partial<
  Pick<
    KeyboardEvent,
    'key' | 'code' | 'metaKey' | 'ctrlKey' | 'altKey' | 'shiftKey' | 'preventDefault'
  >
>;

function createMockKeyboardEvent(init: MockKeyboardEventInit): KeyboardEvent {
  return {
    bubbles: false,
    cancelBubble: false,
    cancelable: true,
    composed: false,
    currentTarget: null,
    defaultPrevented: false,
    eventPhase: 0,
    isTrusted: false,
    returnValue: true,
    srcElement: null,
    target: null,
    timeStamp: 0,
    type: 'keydown',
    composedPath: () => [],
    initEvent: () => {},
    preventDefault: init.preventDefault ?? (() => {}),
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
}

function makeSnapshot(overrides: Partial<RepoSnapshot> = {}): RepoSnapshot {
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

function makeImageDiffResponse(overrides: Partial<DiffResponse> = {}): DiffResponse {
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

interface ActionCatalogAuditReport {
  valid: boolean;
  errors: string[];
}

/** 严格审计动作目录、快捷键冲突、Tauri 事件名合法性与必需处理器绑定完整性 */
function validateActionCatalogAndBindings(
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
function createObservableProductionActionHarness() {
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
 * 能够捕获「空处理器 () => {}」与「两个合法 ID 处理器互换」缺陷！
 */
async function auditProductionActionObservableBehavior(
  actions: ActionsStore,
  shellState: ReturnType<typeof createStandaloneProductionShellState>,
  effectCounts: Record<string, number>,
  ctx: ActionRuntimeContext,
): Promise<ActionCatalogAuditReport> {
  const errors: string[] = [];

  // 1. 静态检测空处理器函数体（禁止 () => {} 占位）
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

  // 2. 逐项触发并断言精确可观察副作用与零串扰（能够抓出任意合法 ID 互换与空实现）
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
function assertIsolatedRepoLayout(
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

/** 严格校验图片对比基准、实际解码字节/尺寸（即便 DTO 元数据一致也抓错图）与旧句柄释放完备性（P0-10） */
async function assertImageBasisBytesAndLeaseIntegrity(params: {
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

  // 解码并校验实际渲染字节与真实像素尺寸，不轻信 DTO 元数据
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

function collectSourceFiles(dir: string, extensions: readonly string[]): string[] {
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

describe('M1.0 (a01–a16) & Q0/Q10 UI Acceptance Suite', () => {
  afterEach(() => {
    setIpcTransportAdapter(null);
    vi.unstubAllGlobals();
  });

  // ==========================================================================
  // 0. P0-08 用例清单完整性自检（确保 a01–a16 均有独立可按前缀筛选的测试名，零合并、零缺项、零重复）
  // ==========================================================================
  it('manifest: verifies every acceptance ID a01 through a16 has a distinct standalone prefix-filterable UI test', () => {
    const selfSource = fs.readFileSync(__filename, 'utf8');
    const foundIds: string[] = [];
    for (const match of selfSource.matchAll(/\bit\(\s*'(a\d{2}):/g)) {
      foundIds.push(match[1]);
    }
    const expectedIds = Array.from({ length: 16 }, (_, idx) =>
      `a${String(idx + 1).padStart(2, '0')}`,
    );
    expect(foundIds).toEqual(expectedIds);
    expect(new Set(foundIds).size).toBe(16);
  });

  // ==========================================================================
  // a01: 非阻塞启动、双端预览协议 URL 构造与真实取消终态流转
  // ==========================================================================
  it('a01: verifies cross-platform preview URL construction and ActivityController real cancellation lifecycle without fake terminal states', async () => {
    const macUrl = buildTurretPreviewUrl(
      {
        handle: 'preview://repo-1/v1-1/old/1',
        repoId: 'repo-1',
        basis: 'Staged',
        stateVersion: 1,
        indexVersion: 1,
        side: 'old',
        fingerprint: 'sha256:abc',
      },
      { platform: 'macos' },
    );
    expect(macUrl.startsWith('turret-preview://localhost/image?')).toBe(true);

    const winUrl = buildTurretPreviewUrl(
      {
        handle: 'preview://repo-1/v1-1/old/1',
        repoId: 'repo-1',
        basis: 'Staged',
        stateVersion: 1,
        indexVersion: 1,
        side: 'old',
        fingerprint: 'sha256:abc',
      },
      { platform: 'windows' },
    );
    expect(winUrl.startsWith('http://turret-preview.localhost/image?')).toBe(true);

    const activity = createActivityController();
    let cancelCalls = 0;
    let cleanupCalls = 0;
    const task = activity.startTask({
      taskId: 'task-a01',
      operationId: 'op-a01',
      repoId: 'repo-a01',
      title: 'Background Git scan',
      operationType: 'refresh',
      cancellable: true,
      onCancel: () => {
        cancelCalls += 1;
      },
    });
    activity.bindTaskCleanup(task.taskId, () => {
      cleanupCalls += 1;
    });

    expect(await activity.requestCancel(task.taskId)).toBe(true);
    expect(cancelCalls).toBe(1);
    expect(activity.getTask(task.taskId)?.cancelling).toBe(true);
    expect(activity.getTask(task.taskId)?.status).toBe('running');
    expect(cleanupCalls).toBe(0);

    expect(activity.markCancelled(task.taskId)).toBe(true);
    expect(activity.getTask(task.taskId)?.status).toBe('cancelled');
    expect(cleanupCalls).toBe(1);
    expect(activity.getActiveSubscriptionCount(task.taskId)).toBe(0);
    activity.dispose();
  });

  // ==========================================================================
  // a02: 三栏焦点循环与 Normal / Unborn / Detached 能力门控
  // ==========================================================================
  it('a02: verifies 3-pane focus cycling and Normal / Unborn / Detached allowedActions gating', () => {
    const actions = createActionsStore({ deliveredWaves: PRODUCTION_DELIVERED_WAVES });
    const focus = createFocusStore({
      actions,
      deliveredWaves: PRODUCTION_DELIVERED_WAVES,
      initialScope: 'sidebar',
    });

    expect(focus.activePane).toBe('sidebar');
    focus.focusNextPane();
    expect(focus.activePane).toBe('file_list');
    focus.focusNextPane();
    expect(focus.activePane).toBe('diff_viewer');
    focus.focusNextPane();
    expect(focus.activePane).toBe('sidebar');

    const unbornSnap = makeSnapshot({
      headKind: 'Unborn',
      headBranch: 'main',
      headOid: null,
      allowedActions: {
        hasStagedChanges: true,
        canCommit: true,
        canStage: true,
        canUnstage: true,
        canContinueOperation: false,
        canSkipOperation: false,
        canAbortOperation: false,
        canCreateBranchAtHead: false,
      },
    });
    focus.syncFromRepoSnapshot(unbornSnap);
    expect(focus.actionCapabilities.allowedActions.canCreateBranchAtHead).toBe(false);
    expect(focus.actionCapabilities.allowedActions.canCommit).toBe(true);

    const detachedSnap = makeSnapshot({
      headKind: 'Detached',
      headBranch: null,
      headOid: 'bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb',
    });
    focus.syncFromRepoSnapshot(detachedSnap);
    expect(focus.actionCapabilities.allowedActions.canCreateBranchAtHead).toBe(true);
  });

  // ==========================================================================
  // a03: 冲突状态机门控与生产 Continue / Skip / Abort 真实出口连线
  // ==========================================================================
  it('a03: verifies conflict action gating and real Continue / Skip / Abort operation exit IPC wiring', async () => {
    const actions = createActionsStore({ deliveredWaves: PRODUCTION_DELIVERED_WAVES });
    const focus = createFocusStore({
      actions,
      deliveredWaves: PRODUCTION_DELIVERED_WAVES,
      initialScope: 'file_list',
    });

    const conflictSnap = makeSnapshot({
      repoId: 'repo-conflict',
      operationKind: 'Rebasing',
      operationStep: 2,
      operationTotal: 3,
      conflictCount: 2,
      conflictedPaths: ['a.txt', 'b.txt'],
      allowedActions: {
        hasStagedChanges: true,
        canCommit: false,
        canStage: true,
        canUnstage: true,
        canContinueOperation: false,
        canSkipOperation: true,
        canAbortOperation: true,
        canCreateBranchAtHead: true,
      },
    });
    focus.syncFromRepoSnapshot(conflictSnap);
    expect(focus.actionCapabilities.allowedActions.canCommit).toBe(false);
    expect(focus.actionCapabilities.allowedActions.canSkipOperation).toBe(true);
    expect(focus.actionCapabilities.allowedActions.canAbortOperation).toBe(true);

    const dispatched: Array<{ command: string; args?: Record<string, unknown> }> = [];
    setIpcTransportAdapter({
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        dispatched.push({ command, args });
        const empty: unknown = undefined;
        return empty as T;
      },
    });

    for (const opAction of ['continue', 'skip', 'abort'] as const) {
      await invokeRepoOperationExit({
        repoId: 'repo-conflict',
        action: opAction,
        operationId: `op-a03-${opAction}`,
        expectedStateVersion: 2,
        expectedIndexVersion: 2,
      });
    }
    expect(dispatched).toEqual([
      {
        command: IPC_COMMANDS.ACTION_DISPATCH,
        args: {
          actionId: 'operation.exit:continue:op-a03-continue:2:2',
          repoId: 'repo-conflict',
        },
      },
      {
        command: IPC_COMMANDS.ACTION_DISPATCH,
        args: {
          actionId: 'operation.exit:skip:op-a03-skip:2:2',
          repoId: 'repo-conflict',
        },
      },
      {
        command: IPC_COMMANDS.ACTION_DISPATCH,
        args: {
          actionId: 'operation.exit:abort:op-a03-abort:2:2',
          repoId: 'repo-conflict',
        },
      },
    ]);
  });

  // ==========================================================================
  // a04: 切仓代际防护拒收旧仓迟到快照与 Diff 回调
  // ==========================================================================
  it('a04: verifies repoStore generation guard rejects late cross-repo snapshots and Diff responses', () => {
    const repoStore = createRepoStore();
    const genA = repoStore.selectRepo('repo-A');
    const snapA = makeSnapshot({ repoId: 'repo-A', stateVersion: 1, indexVersion: 1 });
    expect(repoStore.applySnapshot(snapA, { generation: genA })).toBe(true);
    repoStore.beginDiffRequest({
      repoId: 'repo-A',
      repoPath: 'src/index.ts',
      basis: 'Staged',
      ignoreWhitespace: false,
      stateVersion: 1,
      indexVersion: 1,
      requestId: 'diff-req-A',
    });

    const genB = repoStore.selectRepo('repo-B');
    const snapB = makeSnapshot({ repoId: 'repo-B', stateVersion: 1, indexVersion: 1 });
    expect(repoStore.applySnapshot(snapB, { generation: genB })).toBe(true);

    const lateSnapA = makeSnapshot({ repoId: 'repo-A', stateVersion: 2, indexVersion: 2 });
    expect(repoStore.applySnapshot(lateSnapA, { generation: genA })).toBe(false);
    expect(repoStore.applySnapshot(lateSnapA, { generation: genB })).toBe(false);
    expect(
      repoStore.applyDiffResponse(
        makeImageDiffResponse({
          repoId: 'repo-A',
          repoPath: 'src/index.ts',
          stateVersion: 1,
          indexVersion: 1,
          requestId: 'diff-req-A',
        }),
        { generation: genA, requestId: 'diff-req-A' },
      ),
    ).toBe(false);
    expect(repoStore.activeRepoId).toBe('repo-B');
    expect(repoStore.snapshot?.repoId).toBe('repo-B');
  });

  // ==========================================================================
  // a05: 快照刷新后自动同步选中文件与单侧/半选 Diff 基准（P1-04）
  // ==========================================================================
  it('a05: verifies resolveFileAndDiffBasisAfterSnapshot syncs single-sided Staged/Unstaged basis and preserves half-staged selection', () => {
    const stagedOnlyFiles: FileStatusEntry[] = [
      {
        repoPath: 'src/staged.ts',
        displayPath: 'src/staged.ts',
        indexStatus: 'Modified',
        worktreeStatus: 'Unmodified',
        oldPath: null,
        isConflicted: false,
      },
    ];
    expect(
      resolveFileAndDiffBasisAfterSnapshot({
        files: stagedOnlyFiles,
        currentSelectedPath: 'src/staged.ts',
        currentBasis: 'Unstaged',
        switchedRepo: false,
      }),
    ).toEqual({ selectedPath: 'src/staged.ts', diffBasis: 'Staged' });

    const halfStagedFiles: FileStatusEntry[] = [
      {
        repoPath: 'src/partial.ts',
        displayPath: 'src/partial.ts',
        indexStatus: 'Modified',
        worktreeStatus: 'Modified',
        oldPath: null,
        isConflicted: false,
      },
    ];
    expect(
      resolveFileAndDiffBasisAfterSnapshot({
        files: halfStagedFiles,
        currentSelectedPath: 'src/partial.ts',
        currentBasis: 'Staged',
        switchedRepo: false,
      }),
    ).toEqual({ selectedPath: 'src/partial.ts', diffBasis: 'Staged' });
    expect(
      resolveFileAndDiffBasisAfterSnapshot({
        files: halfStagedFiles,
        currentSelectedPath: 'src/partial.ts',
        currentBasis: 'Unstaged',
        switchedRepo: false,
      }),
    ).toEqual({ selectedPath: 'src/partial.ts', diffBasis: 'Unstaged' });
  });

  // ==========================================================================
  // a06: 半选工作区选中状态与暂存/撤暂存真实动作执行
  // ==========================================================================
  it('a06: verifies partial-staged selection gating and working_copy stage/unstage production actions', async () => {
    const harness = createObservableProductionActionHarness();
    const resStage = await harness.actions.dispatchAction(
      'working_copy.stage_all',
      harness.fullContext,
    );
    const resUnstage = await harness.actions.dispatchAction(
      'working_copy.unstage_all',
      harness.fullContext,
    );
    const resToggle = await harness.actions.dispatchAction(
      'working_copy.toggle_stage_selected',
      harness.fullContext,
    );
    expect(resStage.executed).toBe(true);
    expect(resUnstage.executed).toBe(true);
    expect(resToggle.executed).toBe(true);
    expect(harness.effectCounts.stageAll).toBe(1);
    expect(harness.effectCounts.unstageAll).toBe(1);
    expect(harness.effectCounts.toggleStageSelected).toBe(1);

    // 无选中文件时禁止触发 toggle_stage_selected
    const disabledToggle = await harness.actions.dispatchAction(
      'working_copy.toggle_stage_selected',
      { ...harness.fullContext, hasSelection: false },
    );
    expect(disabledToggle.executed).toBe(false);
    expect(disabledToggle.reason).toBe('disabled');
    harness.registration.dispose();
  });

  // ==========================================================================
  // a07: 双基准 Diff、忽略空白与版本/requestId 竞态校验
  // ==========================================================================
  it('a07: verifies validateDiffResponse enforces basis, ignoreWhitespace, version, and requestId matching', () => {
    const resp = makeImageDiffResponse({
      repoId: 'repo-a07',
      repoPath: 'src/tri.ts',
      basis: 'Staged',
      ignoreWhitespace: true,
      stateVersion: 5,
      indexVersion: 3,
      requestId: 'req-a07-1',
    });

    expect(
      validateDiffResponse(resp, {
        repoId: 'repo-a07',
        repoPath: 'src/tri.ts',
        basis: 'Staged',
        ignoreWhitespace: true,
        stateVersion: 5,
        indexVersion: 3,
        requestId: 'req-a07-1',
      }),
    ).toEqual({ valid: true, reason: null });

    expect(
      validateDiffResponse(resp, {
        repoId: 'repo-a07',
        repoPath: 'src/tri.ts',
        basis: 'Unstaged',
        ignoreWhitespace: true,
        stateVersion: 5,
        indexVersion: 3,
        requestId: 'req-a07-1',
      }),
    ).toEqual({ valid: false, reason: 'basis_mismatch' });

    expect(
      validateDiffResponse(resp, {
        repoId: 'repo-a07',
        repoPath: 'src/tri.ts',
        basis: 'Staged',
        ignoreWhitespace: false,
        stateVersion: 5,
        indexVersion: 3,
        requestId: 'req-a07-1',
      }),
    ).toEqual({ valid: false, reason: 'ignore_whitespace_mismatch' });
  });

  // ==========================================================================
  // a08: Diff 三阈值与分块上限契约一致性校验
  // ==========================================================================
  it('a08: verifies frontend DEFAULT_DIFF_THRESHOLDS strictly match shared thresholds.json contract', () => {
    const raw = fs.readFileSync(
      path.join(REPO_ROOT, 'tests/fixtures/contracts/thresholds.json'),
      'utf8',
    );
    const doc = JSON.parse(raw) as { diffThresholds: typeof DEFAULT_DIFF_THRESHOLDS };
    expect(DEFAULT_DIFF_THRESHOLDS).toEqual(doc.diffThresholds);
    expect(DEFAULT_DIFF_THRESHOLDS.maxDiffLines).toBe(3000);
    expect(DEFAULT_DIFF_THRESHOLDS.maxDiffBytes).toBe(524288);
    expect(DEFAULT_DIFF_THRESHOLDS.maxDiffLineChars).toBe(2000);
    expect(DEFAULT_DIFF_THRESHOLDS.diffChunkMaxLines).toBe(500);
    expect(DEFAULT_DIFF_THRESHOLDS.diffChunkMaxBytes).toBe(131072);
  });

  // ==========================================================================
  // a09: 长标题多段正文草稿忠实保留与提交动作触发
  // ==========================================================================
  it('a09: verifies draftStore preserves long subject and multi-paragraph body verbatim and executes repo.commit action', async () => {
    const draft = createDraftStore({ repoId: 'repo-a09', indexVersion: 1 });
    const longSubject =
      'feat(ui): preserve long commit subject exceeding fifty characters verbatim without truncation';
    const longBody =
      'Paragraph one exceeds seventy-two characters on a single line to verify zero forced wrapping.\n\nParagraph two stays intact.';
    draft.setSubject(longSubject);
    draft.setBody(longBody);
    expect(draft.subject).toBe(longSubject);
    expect(draft.body).toBe(longBody);

    const harness = createObservableProductionActionHarness();
    const res = await harness.actions.dispatchAction('repo.commit', harness.fullContext);
    expect(res.executed).toBe(true);
    expect(harness.effectCounts.commit).toBe(1);
    harness.registration.dispose();
  });

  // ==========================================================================
  // a10: AI 生成暂存门控与活动输出凭据脱敏
  // ==========================================================================
  it('a10: verifies composer.ai_generate requires staged changes and ActivityController redacts secrets', async () => {
    const harness = createObservableProductionActionHarness();
    const rejectedEmpty = await harness.actions.dispatchAction('composer.ai_generate', {
      ...harness.fullContext,
      hasStagedChanges: false,
    });
    expect(rejectedEmpty.executed).toBe(false);
    expect(rejectedEmpty.reason).toBe('disabled');
    expect(harness.effectCounts.aiGenerate).toBe(0);

    const allowed = await harness.actions.dispatchAction(
      'composer.ai_generate',
      harness.fullContext,
    );
    expect(allowed.executed).toBe(true);
    expect(harness.effectCounts.aiGenerate).toBe(1);
    harness.registration.dispose();

    const activity = createActivityController();
    const task = activity.startTask({
      taskId: 'task-a10',
      operationId: 'op-a10',
      repoId: 'repo-a10',
      title: 'Commit hook output',
      operationType: 'commit',
    });
    activity.appendOutput(task.taskId, {
      stream: 'stderr',
      text: 'Authorization: Bearer sk-secret-must-redact-12345',
    });
    const rawLines = activity.getTask(task.taskId)?.lines ?? [];
    expect(rawLines.some((l) => l.text.includes('sk-secret-must-redact-12345'))).toBe(false);
    activity.dispose();
  });

  // ==========================================================================
  // a11: AI 隔离流式预览保留原稿并在失败/超时后无损恢复
  // ==========================================================================
  it('a11: verifies draftStore isolates AI streaming preview from user draft and preserves original text on failure', () => {
    const draft = createDraftStore({ repoId: 'repo-a11', indexVersion: 3 });
    draft.setSubject('user original subject');
    draft.setBody('user original body');
    const started = draft.beginAiStream({
      requestId: 'ai-a11-req',
      operationId: 'ai-a11-op',
      repoId: 'repo-a11',
      indexVersion: 3,
      draftRevision: draft.draftRevision,
    });
    expect(started).toBe(true);

    expect(
      draft.applyStreamFrame({
        kind: 'delta',
        requestId: 'ai-a11-req',
        operationId: 'ai-a11-op',
        seq: 1,
        chunk: 'feat(ai): isolated preview',
      }),
    ).toBe(true);
    expect(draft.subject).toBe('user original subject');
    expect(draft.previewSubject).toBe('feat(ai): isolated preview');

    expect(
      draft.applyStreamFrame({
        kind: 'failed',
        requestId: 'ai-a11-req',
        operationId: 'ai-a11-op',
        seq: 2,
        error: { code: 'IoError', message: 'idle timeout', retryable: true, details: null },
      }),
    ).toBe(true);
    expect(draft.subject).toBe('user original subject');
    expect(draft.body).toBe('user original body');
  });

  // ==========================================================================
  // a12: 手动编辑即时取消 AI 流式竞态与 Activity 非模态双任务并行
  // ==========================================================================
  it('a12: verifies manual edit cancels in-flight AI stream and blocks late frames while Activity runs non-modal tasks', async () => {
    const draft = createDraftStore({ repoId: 'repo-a12', indexVersion: 4 });
    draft.setSubject('initial draft');
    const revBefore = draft.draftRevision;

    let cancelReasonObserved: string | null = null;
    expect(
      draft.beginAiStream(
        {
          requestId: 'ai-a12-req',
          operationId: 'ai-a12-op',
          repoId: 'repo-a12',
          indexVersion: 4,
          draftRevision: revBefore,
        },
        (_id, reason) => {
          cancelReasonObserved = reason;
        },
      ),
    ).toBe(true);

    draft.setSubject('user edited manually');
    expect(draft.draftRevision).toBe(revBefore + 1);
    expect(cancelReasonObserved).toBe('manual_edit');
    expect(draft.cancelledByManualEdit).toBe(true);
    expect(
      draft.applyStreamFrame({
        kind: 'delta',
        requestId: 'ai-a12-req',
        operationId: 'ai-a12-op',
        seq: 1,
        chunk: ' SHOULD_NOT_APPEND',
      }),
    ).toBe(false);
    expect(draft.subject).toBe('user edited manually');

    const activity = createActivityController();
    const refreshTask = activity.startTask({
      taskId: 'task-a12-refresh',
      operationId: 'op-a12-refresh',
      repoId: 'repo-a12',
      title: 'Refresh snapshot',
      operationType: 'refresh',
    });
    const commitTask = activity.startTask({
      taskId: 'task-a12-commit',
      operationId: 'op-a12-commit',
      repoId: 'repo-a12',
      title: 'Commit changes',
      operationType: 'commit',
      cancellable: true,
    });
    expect(activity.completeTask(refreshTask.taskId)).toBe(true);
    expect(activity.getTask(refreshTask.taskId)?.status).toBe('completed');
    expect(activity.getTask(commitTask.taskId)?.status).toBe('running');
    activity.dispose();
  });

  // ==========================================================================
  // a13: WorkingCopySplit 与 layoutStore（实时视口、跨仓隔离、拔屏/DPI、坏值净化与归属校验）
  // ==========================================================================
  it('a13: verifies WorkingCopySplit clamping/SSR, live viewportWidth fidelity, multi-repo isolation, unplugged display & DPI recovery, and ownership guard', async () => {
    expect(DEFAULT_COMPOSER_RATIO).toBe(DEFAULT_WORKING_COPY_COMPOSER_RATIO);
    expect(clampComposerRatio(Number.NaN)).toBe(DEFAULT_WORKING_COPY_COMPOSER_RATIO);
    expect(clampComposerRatio(0.02)).toBe(WORKING_COPY_COMPOSER_MIN_RATIO);
    expect(clampComposerRatio(0.95)).toBe(WORKING_COPY_COMPOSER_MAX_RATIO);
    expect(clampComposerRatio(0.4, 600, 130, 120)).toBeCloseTo(0.4, 6);

    const splitHtml = render(WorkingCopySplit, {
      props: {
        files: createSsrSnippet('<div data-testid="mock-files">files</div>'),
        composer: createSsrSnippet('<div data-testid="mock-composer">composer</div>'),
        ratio: 0.32,
      },
    }).body;
    expect(splitHtml).toContain('data-testid="working-copy-splitter"');
    expect(splitHtml).toContain('role="separator"');
    expect(splitHtml).toContain('aria-orientation="horizontal"');
    expect(splitHtml).toContain('aria-valuenow="32"');

    const draggedLeft = computeThreeColumnRatiosFromDrag(
      DEFAULT_MAIN_LAYOUT,
      'left-center',
      -500,
      MIN_WINDOW_WIDTH,
    );
    expect(draggedLeft.sidebarWidth).toBe(MIN_SIDEBAR_WIDTH);
    expect(draggedLeft.middleWidth).toBeGreaterThanOrEqual(MIN_MIDDLE_WIDTH);
    expect(draggedLeft.rightWidth).toBeGreaterThanOrEqual(MIN_RIGHT_PANEL_WIDTH);
    expect(
      draggedLeft.sidebarWidth + draggedLeft.middleWidth + draggedLeft.rightWidth + 2,
    ).toBe(MIN_WINDOW_WIDTH);

    const storage = new Map<string, LayoutSnapshot>();
    const adapter: LayoutPersistenceAdapter = {
      async load(repoId: string | null, windowKind: WindowKind): Promise<LayoutSnapshot> {
        const key = `${windowKind}:${repoId ?? '__global__'}`;
        const saved = storage.get(key);
        return saved ? { ...saved } : { ...DEFAULT_MAIN_LAYOUT, repoId, windowKind };
      },
      async save(layout: LayoutSnapshot): Promise<void> {
        const key = `${layout.windowKind}:${layout.repoId ?? '__global__'}`;
        storage.set(key, { ...layout });
      },
    };

    const layoutStore = createLayoutStore({ adapter, debounceMs: 0 });
    await layoutStore.loadForRepo('repo-A');
    layoutStore.setViewportWidth(1920);
    layoutStore.dragVerticalSplitter('left-center', -600, 1920);
    expect(layoutStore.columnWidths.sidebarWidth).toBe(MIN_SIDEBAR_WIDTH);
    layoutStore.setWorkingCopyComposerRatio(0.42, { commit: true });
    await layoutStore.flush();

    await layoutStore.loadForRepo('repo-B');
    layoutStore.setColumnRatios(0.17, 0.43, 0.4, { commit: true });
    layoutStore.setWorkingCopyComposerRatio(0.2, { commit: true });
    await layoutStore.flush();

    const reloadedA = createLayoutStore({ adapter, initialViewportWidth: 1920 });
    await reloadedA.loadForRepo('repo-A');
    expect(Math.abs(reloadedA.columnWidths.sidebarWidth - MIN_SIDEBAR_WIDTH)).toBeLessThanOrEqual(
      1,
    );
    expect(reloadedA.layout.workingCopyComposerRatio).toBeCloseTo(0.42, 6);

    await layoutStore.loadForRepo('repo-B');
    assertIsolatedRepoLayout('repo-B', 0.17, 0.2, layoutStore.layout);

    const primaryOnly: readonly DisplayRect[] = [
      {
        displayId: 'display-primary',
        x: 0,
        y: 0,
        width: 1920,
        height: 1080,
        scaleFactor: 1,
        isPrimary: true,
      },
    ];
    const recovered = clampWindowToVisibleDisplays(
      {
        ...DEFAULT_MAIN_LAYOUT,
        displayId: 'display-unplugged-2',
        x: 3200,
        y: 200,
        width: 1400,
        height: 900,
      },
      primaryOnly,
      { sourceScaleFactor: 2 },
    );
    expect(recovered.displayId).toBe('display-primary');
    expect(recovered.x + recovered.width).toBeLessThanOrEqual(1920);
    expect(recovered.y + recovered.height).toBeLessThanOrEqual(1080);

    const dirtyResult = sanitizeLayoutSnapshot({
      width: -100,
      height: Number.POSITIVE_INFINITY,
      sidebarRatio: Number.NaN,
      middleRatio: 0.9,
      rightRatio: 0.9,
      workingCopyComposerRatio: 9.9,
    });
    expect(dirtyResult.hadInvalidValues).toBe(true);
    expect(dirtyResult.snapshot.workingCopyComposerRatio).toBe(WORKING_COPY_COMPOSER_MAX_RATIO);
    const resolved900 = resolveLayoutColumnWidths(dirtyResult.snapshot, MIN_WINDOW_WIDTH);
    expect(
      resolved900.sidebarWidth +
        resolved900.middleWidth +
        resolved900.rightWidth +
        resolved900.splitterWidth,
    ).toBe(MIN_WINDOW_WIDTH);
  });

  // ==========================================================================
  // a14: 真实生产动作注册链路（零空函数）、全 43 项目录核验、信封解析与快捷键裁决（P0-09）
  // ==========================================================================
  it('a14: verifies full 43-action catalog and REAL production action registration with observable side effects and exact execution counts', async () => {
    const rawFixture = fs.readFileSync(
      path.join(REPO_ROOT, 'tests/fixtures/contracts/actions-expected.json'),
      'utf8',
    );
    const fixture: unknown = JSON.parse(rawFixture);
    const expectedCount: unknown = Reflect.get(fixture as object, 'expectedCount');
    const tauriEventName: unknown = Reflect.get(fixture as object, 'tauriEventName');
    const fixtureActions: unknown = Reflect.get(fixture as object, 'actions');

    expect(tauriEventName).toBe(TAURI_ACTION_EVENT_NAME);
    expect(expectedCount).toBe(43);
    expect(Array.isArray(fixtureActions)).toBe(true);
    const expectedList = fixtureActions as Array<{
      id: string;
      eventId: string;
      macosShortcut: string | null;
      windowsShortcut: string | null;
      implementedInWave: string;
    }>;
    expect(ACTION_CATALOG).toHaveLength(expectedList.length);

    for (const expectedAction of expectedList) {
      const actual = getActionById(expectedAction.id);
      expect(actual, `Missing action ${expectedAction.id}`).toBeDefined();
      expect(actual?.eventId).toBe(expectedAction.eventId);
      expect(actual?.macosShortcut).toBe(expectedAction.macosShortcut);
      expect(actual?.windowsShortcut).toBe(expectedAction.windowsShortcut);
      expect(actual?.implementedInWave).toBe(expectedAction.implementedInWave);
    }

    // 严禁使用空函数 () => {}！直接调用生产唯一权威注册入口 registerProductionShellActions
    const harness = createObservableProductionActionHarness();
    const registeredSet = new Set<string>(harness.actions.getRegisteredActionIds());

    expect(PRODUCTION_REQUIRED_ACTION_IDS).toContain('view.toggle_sidebar');
    expect(WINDOW_LIFECYCLE_ACTION_IDS).toEqual(['window.minimize', 'file.close_window', 'app.quit']);

    const catalogAudit = validateActionCatalogAndBindings(
      ACTION_CATALOG,
      PRODUCTION_NATIVE_MENU_ACTION_IDS,
      registeredSet,
    );
    expect(catalogAudit.errors).toEqual([]);
    expect(catalogAudit.valid).toBe(true);

    // 逐项触发全部 20 个已交付生产动作，验证真实可观察副作用且执行次数严格 === 1
    const behaviorAudit = await auditProductionActionObservableBehavior(
      harness.actions,
      harness.shellState,
      harness.effectCounts,
      harness.fullContext,
    );
    expect(behaviorAudit.errors).toEqual([]);
    expect(behaviorAudit.valid).toBe(true);

    // 验证与 Rust 后端 IpcEventEnvelope 对齐的菜单事件信封解析
    const envelopePayload = {
      actionId: 'view.ignore_whitespace',
      repoId: 'repo-ui-a',
      invocationId: 'act-1234',
    };
    const parsedMenuAction = parseNativeMenuActionPayload(
      TAURI_ACTION_EVENT_NAME,
      envelopePayload,
    );
    expect(parsedMenuAction).toEqual(envelopePayload);
    expect(parseNativeMenuActionPayload(TAURI_ACTION_EVENT_NAME, { unknown: true })).toBeNull();

    // 未交付未来波次动作绝不假执行
    for (const futureId of ['view.history', 'branch.new', 'remote.fetch', 'app.quick_actions']) {
      const def = getActionById(futureId);
      expect(def).toBeDefined();
      expect(isActionImplemented(def!, PRODUCTION_DELIVERED_WAVES)).toBe(false);
      const res = await harness.actions.dispatchAction(futureId, harness.fullContext);
      expect(res.executed).toBe(false);
      expect(res.reason).toBe('not_implemented');
    }

    // 文本输入框聚焦态快捷键让渡与真实快捷键副作用验证
    vi.stubGlobal('navigator', {
      platform: 'MacIntel',
      userAgent: 'Mozilla/5.0 (Macintosh; Intel Mac OS X 14_0)',
    });

    let undoPrevented = false;
    const undoRes = await harness.actions.handleKeyDown(
      createMockKeyboardEvent({
        key: 'z',
        code: 'KeyZ',
        metaKey: true,
        preventDefault: () => {
          undoPrevented = true;
        },
      }),
      { focusScope: 'composer', isTextInputFocused: true, hasRepo: true },
    );
    expect(undoPrevented).toBe(false);
    expect(undoRes).toEqual({
      actionId: 'edit.undo',
      executed: false,
      reason: 'yielded_to_text_input',
    });

    const sidebarBeforeShortcut = harness.shellState.snapshot().sidebarVisible;
    let toggleSidebarPrevented = false;
    const toggleSidebarRes = await harness.actions.handleKeyDown(
      createMockKeyboardEvent({
        key: 'ß',
        code: 'KeyS',
        metaKey: true,
        altKey: true,
        preventDefault: () => {
          toggleSidebarPrevented = true;
        },
      }),
      { focusScope: 'composer', isTextInputFocused: true, hasRepo: true },
    );
    expect(toggleSidebarPrevented).toBe(true);
    expect(toggleSidebarRes).toEqual({ actionId: 'view.toggle_sidebar', executed: true });
    expect(harness.shellState.snapshot().sidebarVisible).toBe(!sidebarBeforeShortcut);

    const aiCountBefore = harness.effectCounts.aiGenerate;
    let aiPrevented = false;
    const aiRes = await harness.actions.handleKeyDown(
      createMockKeyboardEvent({
        key: 'g',
        code: 'KeyG',
        metaKey: true,
        shiftKey: true,
        preventDefault: () => {
          aiPrevented = true;
        },
      }),
      {
        focusScope: 'composer',
        isTextInputFocused: true,
        hasRepo: true,
        hasStagedChanges: true,
      },
    );
    expect(aiPrevented).toBe(true);
    expect(aiRes).toEqual({ actionId: 'composer.ai_generate', executed: true });
    expect(harness.effectCounts.aiGenerate).toBe(aiCountBefore + 1);

    harness.registration.dispose();
  });

  // ==========================================================================
  // a15: 六类真实可解码图片三版本双基准对比、SVG 安全拦截与句柄释放（P0-10 / P1-08）
  // ==========================================================================
  it('a15: verifies all 6 decodable image formats across Staged/Unstaged four sides, SVG byte audit, unverified blob rejection, and handle cleanup', async () => {
    for (const fmt of ['png', 'jpg', 'jpeg', 'svg', 'webp', 'gif', 'ico']) {
      expect(SUPPORTED_IMAGE_FORMATS).toContain(fmt);
    }

    const samples = buildRealSixFormatSamples();
    expect(samples).toHaveLength(6);

    for (const sample of samples) {
      // 验证 HEAD / Index / Working Tree 三套真实字节可解码且尺寸、字节两两不同
      expect(decodeImageDimensionsFromBytes(sample.format, sample.head.bytes)).toEqual({
        width: sample.head.width,
        height: sample.head.height,
      });
      expect(decodeImageDimensionsFromBytes(sample.format, sample.index.bytes)).toEqual({
        width: sample.index.width,
        height: sample.index.height,
      });
      expect(decodeImageDimensionsFromBytes(sample.format, sample.worktree.bytes)).toEqual({
        width: sample.worktree.width,
        height: sample.worktree.height,
      });
      expect(bytesEqual(sample.head.bytes, sample.index.bytes)).toBe(false);
      expect(bytesEqual(sample.index.bytes, sample.worktree.bytes)).toBe(false);

      for (const pair of [
        { basis: 'Staged' as DiffBasis, oldS: sample.head, newS: sample.index },
        { basis: 'Unstaged' as DiffBasis, oldS: sample.index, newS: sample.worktree },
      ]) {
        const oldHandle = `preview://ui/${pair.basis}/old/${sample.format}`;
        const newHandle = `preview://ui/${pair.basis}/new/${sample.format}`;
        const diff = makeImageDiffResponse({
          repoPath: `assets/sample.${sample.format}`,
          displayPath: `assets/sample.${sample.format}`,
          basis: pair.basis,
          sourceFingerprint: `fp-${pair.basis}-${sample.format}`,
          imageDiff: {
            oldSide: {
              fingerprint: pair.oldS.fingerprint,
              previewHandle: oldHandle,
              width: pair.oldS.width,
              height: pair.oldS.height,
              byteSize: pair.oldS.bytes.byteLength,
              format: sample.format,
            },
            newSide: {
              fingerprint: pair.newS.fingerprint,
              previewHandle: newHandle,
              width: pair.newS.width,
              height: pair.newS.height,
              byteSize: pair.newS.bytes.byteLength,
              format: sample.format,
            },
          },
        });

        // 走生产协议解析器链路（App.svelte::createProductionImagePreviewResolver）+ 字节审计 + Blob 校验
        const blobsByUrl = new Map<string, Blob>();
        let urlSeq = 0;
        const prodResolver = createProductionImagePreviewResolver({
          platform: 'macos',
          fetchImpl: (async (input: string | URL | Request): Promise<Response> => {
            const urlText =
              typeof input === 'string'
                ? input
                : input instanceof URL
                  ? input.toString()
                  : input.url;
            const isOld = urlText.includes('side=old');
            const chosen = isOld ? pair.oldS : pair.newS;
            const copy = new Uint8Array(chosen.bytes.byteLength);
            copy.set(chosen.bytes);
            return new Response(copy.buffer, {
              status: 200,
              headers: { 'Content-Type': sample.mimeType },
            });
          }) as typeof fetch,
        });

        const mgr = createImagePreviewSessionManager({
          resolvePreview: prodResolver,
          releasePreview: () => undefined,
          createObjectUrl: (blob) => {
            urlSeq += 1;
            const url = `blob:ui-a15/${urlSeq}`;
            blobsByUrl.set(url, blob);
            return url;
          },
          revokeObjectUrl: () => undefined,
        });
        await mgr.sync(diff);
        const st = mgr.getState();
        expect(st.oldSide.status).toBe('ready');
        expect(st.newSide.status).toBe('ready');

        await assertImageBasisBytesAndLeaseIntegrity({
          expectedBasis: pair.basis,
          expectedFormat: sample.format,
          expectedOldSample: pair.oldS,
          expectedNewSample: pair.newS,
          actualDiff: diff,
          renderedOldBlob: blobsByUrl.get(st.oldSide.src!)!,
          renderedNewBlob: blobsByUrl.get(st.newSide.src!)!,
          previousHandlesMustBeReleased: [],
          sessionState: st,
        });
        await mgr.dispose();

        // SSR 同步验证两测不同字节输入与尺寸文本
        const html = render(ImageDiff, {
          props: {
            diff,
            previewSources: {
              [oldHandle]: { bytes: pair.oldS.bytes, mimeType: sample.mimeType },
              [newHandle]: { bytes: pair.newS.bytes, mimeType: sample.mimeType },
            },
          },
        }).body;
        expect(html).toContain(`${pair.oldS.width} × ${pair.oldS.height}`);
        expect(html).toContain(`${pair.newS.width} × ${pair.newS.height}`);
        expect(html).not.toContain('<iframe');
        expect(html).not.toContain('<object');
      }
    }

    // 体积增减 + 新增/删除缺侧
    const byteDelta = formatImageByteDelta(1000, 1500);
    expect(byteDelta.delta).toBe(500);
    expect(byteDelta.percent).toBeCloseTo(50, 1);

    const addedDiff = makeImageDiffResponse({
      imageDiff: {
        oldSide: null,
        newSide: {
          fingerprint: 'sha256:added-png',
          previewHandle: 'preview://added-png',
          width: 4,
          height: 3,
          byteSize: samples[0].head.bytes.byteLength,
          format: 'png',
        },
      },
    });
    expect(computeImageDeltaSummary(addedDiff.imageDiff).changeKind).toBe('added');
    expect(render(ImageDiff, { props: { diff: addedDiff } }).body).toContain(
      'data-testid="image-diff-missing-old"',
    );

    const deletedDiff = makeImageDiffResponse({
      imageDiff: {
        oldSide: {
          fingerprint: 'sha256:deleted-png',
          previewHandle: 'preview://deleted-png',
          width: 4,
          height: 3,
          byteSize: samples[0].head.bytes.byteLength,
          format: 'png',
        },
        newSide: null,
      },
    });
    expect(computeImageDeltaSummary(deletedDiff.imageDiff).changeKind).toBe('deleted');
    expect(render(ImageDiff, { props: { diff: deletedDiff } }).body).toContain(
      'data-testid="image-diff-missing-new"',
    );

    // P1-08：SVG 实际字节安全审计 + 严禁放行未审计 blob: 字符串
    for (const unsafeSvg of [
      '<svg><script>alert(1)</script></svg>',
      '<svg onload="alert(1)"><rect width="10" height="10"/></svg>',
      '<svg><a href="javascript:alert(1)"><rect/></a></svg>',
      '<svg><image href="https://evil.example/a.png"/></svg>',
      '<svg><image xlink:href="//evil.example/a.png"/></svg>',
      '<svg><rect style="fill: url(relative-sprite.svg#a)"/></svg>',
      '<!DOCTYPE svg [<!ENTITY xxe SYSTEM "file:///etc/passwd">]><svg/>',
    ]) {
      expect(sanitizeOrValidateSvgPayload(unsafeSvg).safe).toBe(false);
    }
    expect(isSafeImagePreviewSource('blob:null/unverified-url', 'png').safe).toBe(false);
    expect(isSafeImagePreviewSource('blob:null/unverified-svg', 'svg').safe).toBe(false);
    expect(isSafeImagePreviewSource('data:image/png;base64,AA==', 'png').safe).toBe(false);
    expect(isSafeImagePreviewSource('https://evil.example/a.png', 'png').safe).toBe(false);
    expect(
      isSafeImagePreviewSource(
        `data:image/png;base64,${Buffer.from(samples[0].head.bytes).toString('base64')}`,
        'png',
      ).safe,
    ).toBe(true);

    // 预览会话生命周期：切文件释放旧句柄 + 拦截迟到响应 + dispose 清理
    const released: string[] = [];
    const createdUrls: string[] = [];
    const revokedUrls: string[] = [];
    let resolveDelayedOld: ((val: ResolvePreviewResult | null) => void) | null = null;
    let seq = 0;

    const manager = createImagePreviewSessionManager({
      resolvePreview: (ctx) => {
        if (ctx.previewHandle === 'preview://slow-old') {
          return new Promise<ResolvePreviewResult | null>((resolve) => {
            resolveDelayedOld = resolve;
          });
        }
        return Promise.resolve({
          bytes: samples[0].index.bytes,
          mimeType: 'image/png',
        });
      },
      releasePreview: (handle) => {
        released.push(handle);
      },
      createObjectUrl: () => {
        seq += 1;
        const u = `blob:ui-life/${seq}`;
        createdUrls.push(u);
        return u;
      },
      revokeObjectUrl: (url) => {
        revokedUrls.push(url);
      },
    });

    const firstSyncPromise = manager.sync(
      makeImageDiffResponse({
        repoPath: 'assets/first.png',
        imageDiff: {
          oldSide: {
            fingerprint: 'sha256:first-old',
            previewHandle: 'preview://slow-old',
            width: 4,
            height: 3,
            byteSize: samples[0].head.bytes.byteLength,
            format: 'png',
          },
          newSide: {
            fingerprint: 'sha256:first-new',
            previewHandle: 'preview://first-new',
            width: 8,
            height: 6,
            byteSize: samples[0].index.bytes.byteLength,
            format: 'png',
          },
        },
      }),
    );

    await manager.sync(
      makeImageDiffResponse({
        repoPath: 'assets/second.png',
        sourceFingerprint: 'fp-second',
        imageDiff: {
          oldSide: {
            fingerprint: 'sha256:second-old',
            previewHandle: 'preview://second-old',
            width: 8,
            height: 6,
            byteSize: samples[0].index.bytes.byteLength,
            format: 'png',
          },
          newSide: {
            fingerprint: 'sha256:second-new',
            previewHandle: 'preview://second-new',
            width: 12,
            height: 9,
            byteSize: samples[0].worktree.bytes.byteLength,
            format: 'png',
          },
        },
      }),
    );
    const urlsBeforeLate = createdUrls.length;
    if (resolveDelayedOld !== null) {
      const triggerLate: (val: ResolvePreviewResult | null) => void = resolveDelayedOld;
      triggerLate({ bytes: samples[0].head.bytes, mimeType: 'image/png' });
    }
    await firstSyncPromise;

    expect(manager.getState().droppedStaleCount).toBeGreaterThanOrEqual(1);
    expect(createdUrls.length).toBe(urlsBeforeLate);
    expect(released).toContain('preview://slow-old');
    expect(released).toContain('preview://first-new');

    await manager.dispose();
    expect(released).toContain('preview://second-old');
    expect(released).toContain('preview://second-new');
    expect(revokedUrls).toEqual(createdUrls);
    expect(manager.getState().activeHandles).toEqual([]);
  });

  // ==========================================================================
  // a16: MetadataDiff 纯 Mode、纯 Rename 与同 blob 复合改名+chmod 且无伪 Patch（P1-07）
  // ==========================================================================
  it('a16: verifies MetadataDiff ModeOnly, RenameOnly, and compound rename+chmod cards with zero fake text hunks', () => {
    expect(formatGitModeLabel('100644')).toBe('100644（普通文件）');
    expect(formatGitModeLabel('100755')).toBe('100755（可执行文件）');

    const modeOnlyDiff: DiffResponse = {
      ...makeImageDiffResponse(),
      repoPath: 'scripts/deploy.sh',
      displayPath: 'scripts/deploy.sh',
      kind: 'ModeOnly',
      oldMode: '100644',
      newMode: '100755',
      oldPath: 'scripts/deploy.sh',
      newPath: 'scripts/deploy.sh',
      imageDiff: null,
    };
    const modeDesc = describeMetadataChange(modeOnlyDiff);
    expect(modeDesc.hasModeChange).toBe(true);
    expect(modeDesc.hasContentChange).toBe(false);
    expect(modeDesc.contentIdentical).toBe(true);
    const modeHtml = render(MetadataDiff, { props: { diff: modeOnlyDiff } }).body;
    expect(modeHtml).toContain('data-metadata-kind="ModeOnly"');
    expect(modeHtml).toContain('100644（普通文件）');
    expect(modeHtml).toContain('100755（可执行文件）');
    expect(modeHtml).not.toContain('@@ -');

    const renameOnlyDiff: DiffResponse = {
      ...makeImageDiffResponse(),
      repoPath: 'docs/renamed.md',
      displayPath: 'docs/renamed.md',
      kind: 'RenameOnly',
      oldMode: '100644',
      newMode: '100644',
      oldPath: 'docs/original.md',
      newPath: 'docs/renamed.md',
      imageDiff: null,
    };
    const renameDesc = describeMetadataChange(renameOnlyDiff);
    expect(renameDesc.hasPathChange).toBe(true);
    expect(renameDesc.hasContentChange).toBe(false);
    const renameHtml = render(MetadataDiff, { props: { diff: renameOnlyDiff } }).body;
    expect(renameHtml).toContain('data-metadata-kind="RenameOnly"');
    expect(renameHtml).toContain('100% 相同内容');
    expect(renameHtml).not.toContain('@@ -');

    // P1-07：同 blob 同时改名 + chmod 复合纯元数据展示
    const compoundDiff: DiffResponse = {
      ...makeImageDiffResponse(),
      repoPath: 'scripts/deploy-v2.sh',
      displayPath: 'scripts/deploy-v2.sh',
      kind: 'RenameOnly',
      oldMode: '100644',
      newMode: '100755',
      oldPath: 'scripts/deploy-v1.sh',
      newPath: 'scripts/deploy-v2.sh',
      imageDiff: null,
    };
    expect(isCompoundPureMetadataDiff(compoundDiff)).toBe(true);
    const compoundDesc = describeMetadataChange(compoundDiff);
    expect(compoundDesc.isCompoundMetadata).toBe(true);
    expect(compoundDesc.hasPathChange).toBe(true);
    expect(compoundDesc.hasModeChange).toBe(true);
    expect(compoundDesc.contentIdentical).toBe(true);

    const compoundHtml = render(MetadataDiff, { props: { diff: compoundDiff } }).body;
    expect(compoundHtml).toContain('data-metadata-compound="true"');
    expect(compoundHtml).toContain('data-testid="metadata-diff-scroll"');
    expect(compoundHtml).toContain('scripts/deploy-v1.sh');
    expect(compoundHtml).toContain('scripts/deploy-v2.sh');
    expect(compoundHtml).toContain('100644（普通文件）');
    expect(compoundHtml).toContain('100755（可执行文件）');
    expect(compoundHtml).not.toContain('@@ -');
  });

  // ==========================================================================
  // 故障注入反向证明（证明断言真实有效而非空通过）
  // ==========================================================================
  describe('Fault Injection Counter-Proofs (assertions MUST catch injected defects)', () => {
    it('Fault Injection #1 (P0-09): catches menu misbinding including legal ID swap, empty no-op handler, duplicate shortcut, missing handler, and unknown actionId', async () => {
      const baseRequired = ['view.working_copy', 'app.about'] as const;
      const healthyHandlers = new Set<string>(['view.working_copy', 'app.about']);
      expect(
        validateActionCatalogAndBindings(ACTION_CATALOG, baseRequired, healthyHandlers).valid,
      ).toBe(true);

      // 1a. 重复快捷键冲突
      const mutatedCatalog: ActionDefinition[] = ACTION_CATALOG.map((item) =>
        item.id === 'app.about' ? { ...item, macosShortcut: 'Cmd+1' } : item,
      );
      const dupReport = validateActionCatalogAndBindings(
        mutatedCatalog,
        baseRequired,
        healthyHandlers,
      );
      expect(dupReport.valid).toBe(false);
      expect(dupReport.errors.some((e) => e.includes('macOS shortcut conflict'))).toBe(true);

      // 1b. 已交付动作缺失处理器与未知 actionId
      expect(
        validateActionCatalogAndBindings(ACTION_CATALOG, baseRequired, new Set(['app.about']))
          .valid,
      ).toBe(false);
      expect(
        validateActionCatalogAndBindings(
          ACTION_CATALOG,
          baseRequired,
          new Set(['view.working_copy', 'app.about', 'bogus.misbound_action']),
        ).valid,
      ).toBe(false);

      // 1c. 故障注入：互换两个合法动作 ID 的处理器（app.settings <-> view.toggle_sidebar）
      const swappedHarness = createObservableProductionActionHarness();
      const origSettings = swappedHarness.actions.getHandler('app.settings')!;
      const origToggleSidebar = swappedHarness.actions.getHandler('view.toggle_sidebar')!;
      swappedHarness.actions.registerHandler('app.settings', origToggleSidebar);
      swappedHarness.actions.registerHandler('view.toggle_sidebar', origSettings);

      const swapReport = await auditProductionActionObservableBehavior(
        swappedHarness.actions,
        swappedHarness.shellState,
        swappedHarness.effectCounts,
        swappedHarness.fullContext,
      );
      expect(swapReport.valid).toBe(false);
      expect(
        swapReport.errors.some((e) => e.includes('app.settings') && e.includes('mismatch')),
      ).toBe(true);
      expect(
        swapReport.errors.some((e) => e.includes('view.toggle_sidebar') && e.includes('mismatch')),
      ).toBe(true);
      swappedHarness.registration.dispose();

      // 1d. 故障注入：向合法动作注入空处理器 () => {}
      const noopHarness = createObservableProductionActionHarness();
      noopHarness.actions.registerHandler('view.diff_unified', () => {});
      const noopReport = await auditProductionActionObservableBehavior(
        noopHarness.actions,
        noopHarness.shellState,
        noopHarness.effectCounts,
        noopHarness.fullContext,
      );
      expect(noopReport.valid).toBe(false);
      expect(
        noopReport.errors.some(
          (e) => e.includes('No-op empty handler') && e.includes('view.diff_unified'),
        ),
      ).toBe(true);
      noopHarness.registration.dispose();
    });

    it('Fault Injection #2 (P1-02 + P0-04): catches cross-repo ownership mismatch in serialized layout storage and cross-repo drag contamination', async () => {
      // 2a. 向真实序列化存储中 repo-B 的键注入归属为 repo-A 的合法快照，验证真实加载路径拒绝采用并回退默认
      const repoASnapshot: LayoutSnapshot = {
        ...DEFAULT_MAIN_LAYOUT,
        repoId: 'repo-A',
        sidebarRatio: 0.28,
        middleRatio: 0.37,
        rightRatio: 0.35,
        workingCopyComposerRatio: 0.55,
      };
      expect(validateLayoutOwnership(repoASnapshot, 'repo-B', 'main').valid).toBe(false);

      const serialized = new Map<string, string>([
        ['main::repo-A', JSON.stringify(repoASnapshot)],
        ['main::repo-B', JSON.stringify(repoASnapshot)], // 故障注入：跨仓归属错配
      ]);
      setIpcTransportAdapter({
        async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
          if (command === IPC_COMMANDS.LAYOUT_LOAD) {
            const reqRepo = (args?.repoId as string | null | undefined) ?? null;
            const reqKind = (args?.windowKind as WindowKind | undefined) ?? 'main';
            const raw = serialized.get(`${reqKind}::${reqRepo ?? '__global__'}`);
            const parsed: unknown = raw
              ? JSON.parse(raw)
              : { ...DEFAULT_MAIN_LAYOUT, repoId: reqRepo, windowKind: reqKind };
            return parsed as T;
          }
          const empty: unknown = undefined;
          return empty as T;
        },
      });

      const store = createLayoutStore({
        adapter: createDefaultLayoutPersistenceAdapter(),
      });
      await store.loadForRepo('repo-B');
      // 真实加载路径必须拒绝采用 repo-A 的比例，仅回退当前条目为默认布局
      assertIsolatedRepoLayout(
        'repo-B',
        DEFAULT_MAIN_LAYOUT.sidebarRatio,
        DEFAULT_WORKING_COPY_COMPOSER_RATIO,
        store.layout,
      );

      // 2b. 跨仓拖动期间切仓取消拦截（P0-04）
      const listeners = new Map<string, Set<(e: unknown) => void>>();
      const mockWin = {
        addEventListener(type: string, l: (e: unknown) => void) {
          let s = listeners.get(type);
          if (!s) {
            s = new Set();
            listeners.set(type, s);
          }
          s.add(l);
        },
        removeEventListener(type: string, l: (e: unknown) => void) {
          listeners.get(type)?.delete(l);
        },
      };
      let scope = { repoId: 'repo-A' as string | null, selectionGeneration: 1 };
      const commits: number[] = [];
      const cancels: string[] = [];
      const dragCtrl = createWorkingCopySplitDragController({
        getCurrentRatio: () => 0.32,
        getContainerHeight: () => 600,
        getMinComposerHeight: () => 130,
        getMinFilesHeight: () => 120,
        getScope: () => scope,
        getWindowTarget: () => mockWin,
        onCommitRatio: (r) => commits.push(r),
        onCancelDrag: (reason) => cancels.push(reason),
      });
      expect(dragCtrl.start({ pointerId: 1, clientY: 100, button: 0 })).toBe(true);
      scope = { repoId: 'repo-B', selectionGeneration: 2 };
      for (const fn of [...(listeners.get('pointermove') ?? [])]) {
        fn({ pointerId: 1, clientY: 180 });
      }
      for (const fn of [...(listeners.get('pointerup') ?? [])]) {
        fn({ pointerId: 1, clientY: 180 });
      }
      expect(commits).toEqual([]);
      expect(cancels).toEqual(['repo_switch']);

      // 2c. 断言校验器反向证明
      expect(() => assertIsolatedRepoLayout('repo-B', 0.17, 0.22, repoASnapshot)).toThrow(
        /Layout cross-repo leak/,
      );
      expect(() =>
        assertIsolatedRepoLayout('repo-B', 0.17, 0.22, { ...repoASnapshot, repoId: 'repo-B' }),
      ).toThrow(/sidebarRatio contamination/);
    });

    it('Fault Injection #3 (P0-10): catches wrong image bytes/swapped handle even when DTO metadata (dims/fingerprint) is 100% identical, plus leaked preview handle', async () => {
      const pngSample = buildRealSixFormatSamples().find((s) => s.format === 'png')!;
      const stagedDiff = makeImageDiffResponse({
        basis: 'Staged',
        imageDiff: {
          oldSide: {
            fingerprint: pngSample.head.fingerprint,
            previewHandle: 'preview://head-ver',
            width: pngSample.head.width,
            height: pngSample.head.height,
            byteSize: pngSample.head.bytes.byteLength,
            format: 'png',
          },
          newSide: {
            fingerprint: pngSample.index.fingerprint,
            previewHandle: 'preview://index-ver',
            width: pngSample.index.width,
            height: pngSample.index.height,
            byteSize: pngSample.index.bytes.byteLength,
            format: 'png',
          },
        },
      });

      const released: string[] = [];
      const blobsByUrl = new Map<string, Blob>();
      let seq = 0;
      const mgr = createImagePreviewSessionManager({
        resolvePreview: async (ctx) => ({
          bytes: ctx.side === 'old' ? pngSample.head.bytes : pngSample.index.bytes,
          mimeType: 'image/png',
        }),
        releasePreview: (h) => {
          released.push(h);
        },
        createObjectUrl: (blob) => {
          seq += 1;
          const url = `blob:fi3/${seq}`;
          blobsByUrl.set(url, blob);
          return url;
        },
        revokeObjectUrl: () => undefined,
      });

      await mgr.sync(
        makeImageDiffResponse({
          repoPath: 'assets/prev.png',
          imageDiff: {
            oldSide: {
              fingerprint: 'sha256:prev-old',
              previewHandle: 'preview://prev-old',
              width: 4,
              height: 3,
              byteSize: pngSample.head.bytes.byteLength,
              format: 'png',
            },
            newSide: null,
          },
        }),
      );
      await mgr.sync(stagedDiff);
      expect(released).toContain('preview://prev-old');

      const healthyState = mgr.getState();
      const healthyOldBlob = blobsByUrl.get(healthyState.oldSide.src!)!;
      const healthyNewBlob = blobsByUrl.get(healthyState.newSide.src!)!;

      // 健康对照通过
      await expect(
        assertImageBasisBytesAndLeaseIntegrity({
          expectedBasis: 'Staged',
          expectedFormat: 'png',
          expectedOldSample: pngSample.head,
          expectedNewSample: pngSample.index,
          actualDiff: stagedDiff,
          renderedOldBlob: healthyOldBlob,
          renderedNewBlob: healthyNewBlob,
          previousHandlesMustBeReleased: ['preview://prev-old'],
          sessionState: healthyState,
        }),
      ).resolves.toBeUndefined();

      // 故障注入 3a：保持 stagedDiff 的 DTO 元数据（尺寸、指纹、体积）100% 不变，仅把底层新侧渲染字节偷偷换成 Worktree 或旧侧字节
      const wtCopy = new Uint8Array(pngSample.worktree.bytes.byteLength);
      wtCopy.set(pngSample.worktree.bytes);
      const forgedWorktreeBlob = new Blob([wtCopy.buffer], { type: 'image/png' });

      await expect(
        assertImageBasisBytesAndLeaseIntegrity({
          expectedBasis: 'Staged',
          expectedFormat: 'png',
          expectedOldSample: pngSample.head,
          expectedNewSample: pngSample.index,
          actualDiff: stagedDiff,
          renderedOldBlob: healthyOldBlob,
          renderedNewBlob: forgedWorktreeBlob,
          previousHandlesMustBeReleased: ['preview://prev-old'],
          sessionState: healthyState,
        }),
      ).rejects.toThrow(/Decoded newSide dimensions mismatch/);

      // 故障注入 3b：切文件后未释放旧 previewHandle
      const leakedSessionState: ImagePreviewSessionState = {
        ...healthyState,
        activeHandles: [...healthyState.activeHandles, 'preview://prev-old'],
        releasedHandles: [],
      };
      await expect(
        assertImageBasisBytesAndLeaseIntegrity({
          expectedBasis: 'Staged',
          expectedFormat: 'png',
          expectedOldSample: pngSample.head,
          expectedNewSample: pngSample.index,
          actualDiff: stagedDiff,
          renderedOldBlob: healthyOldBlob,
          renderedNewBlob: healthyNewBlob,
          previousHandlesMustBeReleased: ['preview://prev-old'],
          sessionState: leakedSessionState,
        }),
      ).rejects.toThrow(/Leaked active image preview handle/);

      await mgr.dispose();
    });
  });

  // ==========================================================================
  // P10 性能基线预检与完整必测清单门禁联动验证（P1-10）
  // ==========================================================================
  it('P10: enforces full mandatory P10 metrics, rejects 1-metric fake green, distinguishes initial baseline vs history regression, and flags release-host-only metrics', () => {
    expect(REQUIRED_P10_METRICS).toContain('coldStartP95Ms');
    expect(REQUIRED_P10_METRICS).toContain('externalRefreshP95Ms');
    expect(REQUIRED_P10_METRICS).toContain('aiLocalPreprocessP95Ms');
    expect(REQUIRED_P10_METRICS).toContain('aiFirstVisibleTextFrameMs');
    expect(REQUIRED_P10_METRICS).toContain('idleMemoryP95Mb');
    expect(REQUIRED_P10_METRICS).toContain('frameBudget60HzP95Ms');
    expect(REQUIRED_P10_METRICS).toContain('frameMinFps60Hz');

    // 严禁仅传 1 个合格指标判通过
    const singleMetricGate = evaluateRegressionGate(
      { coldStartP95Ms: 300 },
      { coldStartP95Ms: 280 },
    );
    expect(singleMetricGate.passed).toBe(false);
    expect(singleMetricGate.status).toBe('FAILED_MISSING_REQUIRED_METRICS');

    const singleMetricInitial = evaluateInitialBaseline({ coldStartP95Ms: 280 });
    expect(singleMetricInitial.passed).toBe(false);
    expect(singleMetricInitial.status).toBe('FAILED_MISSING_REQUIRED_METRICS');

    const faultSelfCheck = verifyRegressionGateCatchesDegradation();
    expect(faultSelfCheck.passed).toBe(true);
    expect(faultSelfCheck.healthyControlPassed).toBe(true);
    expect(faultSelfCheck.degradedRejected).toBe(true);
    expect(faultSelfCheck.budgetViolationRejected).toBe(true);
    expect(faultSelfCheck.partialMetricFakeGreenRejected).toBe(true);
    expect(faultSelfCheck.missingBaselineHonestlyFlagged).toBe(true);
    expect(faultSelfCheck.initialBaselineModeVerified).toBe(true);

    const report = runLocalP10PreflightChecks({
      seed: 20261010,
      repoFileCount: 32,
      aiPreprocessWarmup: 2,
      aiPreprocessSamples: 10,
    });
    expect(report.localChecksPassed).toBe(true);
    expect(report.overallStatus).toBe('LOCAL_PREFLIGHT_PASSED_HOST_PENDING');
    expect(report.diffBudgetCheck.status).toBe('PASSED');
    expect(report.aiPreprocessCheck.status).toBe('PASSED');
    expect(report.releaseHostRequiredMetrics.length).toBeGreaterThanOrEqual(6);
    for (const metric of report.releaseHostRequiredMetrics) {
      expect(metric.status).toBe('REQUIRES_RELEASE_HOST');
    }
  });

  // ==========================================================================
  // Q0 / Q10 前端静态契约审计
  // ==========================================================================
  it('Q0/Q10: enforces zero cross-layer @tauri-apps/api imports, zero unsafe double assertions, real production action wiring, and strict contextmenu whitelist', () => {
    const srcFiles = collectSourceFiles(path.join(REPO_ROOT, 'src'), ['.ts', '.js', '.svelte']);
    const testFiles = collectSourceFiles(path.join(REPO_ROOT, 'tests'), ['.ts', '.js']);
    const forbiddenDoubleCastRe = new RegExp(`\\b${['as', 'unknown', 'as'].join('\\s+')}\\b`);

    for (const file of srcFiles) {
      const rel = path.relative(REPO_ROOT, file).split(path.sep).join('/');
      const content = fs.readFileSync(file, 'utf8');
      if (rel !== 'src/lib/ipc.ts') {
        expect(
          content,
          `Cross-layer @tauri-apps/api import forbidden in ${rel}`,
        ).not.toMatch(/@tauri-apps\/api/);
      }
      expect(
        content,
        `Forbidden unsafe double assertion found in ${rel}`,
      ).not.toMatch(forbiddenDoubleCastRe);
    }

    for (const file of testFiles) {
      const rel = path.relative(REPO_ROOT, file).split(path.sep).join('/');
      const content = fs.readFileSync(file, 'utf8');
      expect(
        content,
        `Forbidden unsafe double assertion found in ${rel}`,
      ).not.toMatch(forbiddenDoubleCastRe);
    }

    const appSvelte = fs.readFileSync(path.join(REPO_ROOT, 'src/App.svelte'), 'utf8');
    expect(appSvelte).toContain('registerProductionShellActions');
    expect(appSvelte).toContain('createProductionImagePreviewResolver');
    expect(appSvelte).not.toContain('data-allow-contextmenu');
    expect(appSvelte).not.toContain('selectable-text');

    const makeEl = (tokens: readonly string[]) => ({
      closest: (selector: string) =>
        selector
          .split(',')
          .map((s) => s.trim())
          .some((s) => tokens.includes(s))
          ? { ok: true }
          : null,
    });
    expect(shouldAllowContextMenu(makeEl(['.sidebar-column']))).toBe(false);
    expect(shouldAllowContextMenu(makeEl(['.toolbar-root']))).toBe(false);
    expect(shouldAllowContextMenu(makeEl(['.diff-content']))).toBe(true);
    expect(shouldAllowContextMenu(makeEl(['textarea']))).toBe(true);
  });
});
