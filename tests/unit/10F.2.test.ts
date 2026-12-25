import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import type * as SvelteRuntimeNamespace from 'svelte';
import type { Component } from 'svelte';
import { compile } from 'svelte/compiler';
import { createRenderer, type NodeType } from 'svelte/renderer';
import { render } from 'svelte/server';
import type * as SvelteStoreNamespace from 'svelte/store';
import { afterEach, describe, expect, it } from 'vitest';
import * as ipcModule from '$lib/ipc';
import {
  IPC_COMMANDS,
  setIpcTransportAdapter,
  type DiffBasis,
  type DiffRequest,
  type DiffResponse,
  type ImageDiffMetadata,
  type ImageSideMetadata,
} from '$lib/ipc';
import DiffViewer from '../../src/components/diff-viewer/DiffViewer.svelte';
import * as DiffViewerModule from '../../src/components/diff-viewer/DiffViewer.svelte';
import * as UnifiedDiffModule from '../../src/components/diff-viewer/UnifiedDiff.svelte';
import ImageDiff from '../../src/components/diff-viewer/ImageDiff.svelte';
import * as ImageDiffModule from '../../src/components/diff-viewer/ImageDiff.svelte';
import MetadataDiff from '../../src/components/diff-viewer/MetadataDiff.svelte';
import * as MetadataDiffModule from '../../src/components/diff-viewer/MetadataDiff.svelte';
import * as ImagePreviewModelModule from '../../src/components/diff-viewer/imagePreviewModel';
import * as ImagePreviewEncodingModule from '../../src/components/diff-viewer/imagePreviewEncoding';
import * as ImagePreviewAuditModule from '../../src/components/diff-viewer/imagePreviewAudit';
import * as ImagePreviewSessionSupportModule from '../../src/components/diff-viewer/imagePreviewSessionSupport';
import * as ImagePreviewSessionModule from '../../src/components/diff-viewer/imagePreviewSession';

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const REPO_ROOT = path.resolve(__dirname, '../..');

const svelteClientUrl = pathToFileURL(
  path.resolve(__dirname, '../../node_modules/svelte/src/index-client.js'),
).href;
const svelteRuntime: typeof SvelteRuntimeNamespace = await import(svelteClientUrl);
const { flushSync, mount, unmount } = svelteRuntime;

const svelteStoreClientUrl = pathToFileURL(
  path.resolve(__dirname, '../../node_modules/svelte/src/store/index-client.js'),
).href;
const { fromStore, writable }: typeof SvelteStoreNamespace = await import(svelteStoreClientUrl);

/**
 * 兼容 tsc --noEmit（*.svelte 仅声明默认导出）与 svelte-check 的模块导出读取器。
 */
function readModuleExport<T>(mod: object, exportName: string): T {
  if (!(exportName in mod)) {
    throw new Error(`Expected module export "${exportName}" to exist`);
  }
  const candidate: unknown = Reflect.get(mod, exportName);
  const widened: unknown = candidate;
  return widened as T;
}

/** 按 data-testid 提取单个 HTML 起始标签 */
function extractTagByTestId(html: string, testId: string): string {
  const escaped = testId.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
  const match = new RegExp(`<[^>]*data-testid="${escaped}"[^>]*>`).exec(html);
  expect(match, `Expected element with data-testid="${testId}" to be rendered`).not.toBeNull();
  return match?.[0] ?? '';
}

/** 刷新多轮微任务队列，保证异步 resolvePreview 与清理回调全部落地 */
async function flushMicrotasks(rounds = 8): Promise<void> {
  for (let i = 0; i < rounds; i += 1) {
    await Promise.resolve();
  }
}

// ── 真实可解码六格式图片二进制生成器与解码校验器（杜绝 base64,AA== 伪样本） ──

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

/** 生成完整有效可解码的 RGBA PNG 二进制样本 */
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
    const remaining = raw.length - offset;
    const blockLen = Math.min(remaining, 0xffff);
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

/** 生成完整有效可解码的基线 JPEG 二进制样本 */
function makeValidBaselineJpeg(width: number, height: number, quantValue = 1): Uint8Array {
  const out: number[] = [
    0xff, 0xd8, // SOI
    0xff, 0xe0, 0x00, 0x10, 0x4a, 0x46, 0x49, 0x46, 0x00, 0x01, 0x01, 0x00, 0x00, 0x01, 0x00,
    0x01, 0x00, 0x00, // APP0 JFIF
    0xff, 0xdb, 0x00, 0x43, 0x00, // DQT
  ];
  for (let i = 0; i < 64; i += 1) {
    out.push(quantValue & 0xff);
  }
  // SOF0
  out.push(0xff, 0xc0, 0x00, 0x0b, 0x08);
  writeU16BE(out, height);
  writeU16BE(out, width);
  out.push(0x01, 0x01, 0x11, 0x00);

  // DHT DC0 + AC0
  for (const tableId of [0x00, 0x10]) {
    out.push(
      0xff,
      0xc4,
      0x00,
      0x15,
      tableId,
      0x00,
      0x02,
      0x00,
      0x00,
      0x00,
      0x00,
      0x00,
      0x00,
      0x00,
      0x00,
      0x00,
      0x00,
      0x00,
      0x00,
      0x00,
      0x00,
      0x00,
      0x01,
    );
  }

  // SOS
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
  out.push(0xff, 0xd9); // EOI
  return new Uint8Array(out);
}

/** 生成完整有效可解码的 VP8L 无损 WebP 二进制样本 */
function makeValidVp8lWebp(width: number, height: number, green0: number): Uint8Array {
  const wm1 = width - 1;
  const hm1 = height - 1;
  const vp8x = new Uint8Array([
    0x10,
    0x00,
    0x00,
    0x00,
    wm1 & 0xff,
    (wm1 >>> 8) & 0xff,
    (wm1 >>> 16) & 0xff,
    hm1 & 0xff,
    (hm1 >>> 8) & 0xff,
    (hm1 >>> 16) & 0xff,
  ]);

  const vp8l: number[] = [0x2f];
  const headerBits = ((wm1 & 0x3fff) | ((hm1 & 0x3fff) << 14) | (1 << 28)) >>> 0;
  writeU32LE(vp8l, headerBits);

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

  // Green 2-symbol prefix code
  writeLsbBits(1, 1);
  writeLsbBits(1, 1);
  writeLsbBits(1, 1);
  writeLsbBits(green0 & 0xff, 8);
  writeLsbBits((green0 ^ 0x11) & 0xff, 8);
  // Red / Blue / Alpha 1-symbol prefix codes
  for (const sym of [0x40, 0xc0, 0xff]) {
    writeLsbBits(1, 1);
    writeLsbBits(0, 1);
    writeLsbBits(1, 1);
    writeLsbBits(sym, 8);
  }
  // Distance 1-symbol prefix code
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
  const out: number[] = [];
  out.push(0x52, 0x49, 0x46, 0x46); // RIFF
  writeU32LE(out, riffSize);
  out.push(0x57, 0x45, 0x42, 0x50); // WEBP
  out.push(0x56, 0x50, 0x38, 0x58); // VP8X
  writeU32LE(out, vp8x.length);
  for (const b of vp8x) {
    out.push(b);
  }
  out.push(0x56, 0x50, 0x38, 0x4c); // VP8L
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
function makeValidGif(
  width: number,
  height: number,
  rgb0: readonly [number, number, number],
  rgb1: readonly [number, number, number],
): Uint8Array {
  const out: number[] = [0x47, 0x49, 0x46, 0x38, 0x39, 0x61]; // GIF89a
  writeU16LE(out, width);
  writeU16LE(out, height);
  out.push(0x80, 0x00, 0x00, rgb0[0], rgb0[1], rgb0[2], rgb1[0], rgb1[1], rgb1[2]);
  out.push(0x2c);
  writeU16LE(out, 0);
  writeU16LE(out, 0);
  writeU16LE(out, width);
  writeU16LE(out, height);
  out.push(0x00, 0x02); // local flags=0, LZW min code size=2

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
  writeLsb(4, 3); // Clear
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
  writeLsb(5, 3); // EOI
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
function makeValidIco(
  entries: ReadonlyArray<readonly [number, number, readonly [number, number, number, number]]>,
): Uint8Array {
  const payloads = entries.map(([w, h, rgba]) => makeValidPng(w, h, rgba));
  const headerLen = 6 + 16 * entries.length;
  const out: number[] = [0x00, 0x00, 0x01, 0x00];
  writeU16LE(out, entries.length);
  let offset = headerLen;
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

/** 生成完整安全且尺寸明确的可解码 SVG UTF-8 字节 */
function makeValidSvgBytes(
  width: number,
  height: number,
  versionTag: string,
  fillHex: string,
): Uint8Array {
  const svg =
    `<svg xmlns="http://www.w3.org/2000/svg" width="${width}" height="${height}" viewBox="0 0 ${width} ${height}" data-version="${versionTag}">` +
    `<rect width="${width}" height="${height}" fill="${fillHex}"/></svg>\n`;
  return new TextEncoder().encode(svg);
}

/** 真实解析 PNG / JPEG / SVG / WebP / GIF / ICO 原始字节并校验结构完整性，返回真实像素尺寸 */
function decodeImageDimensionsFromBytes(
  format: string,
  bytes: Uint8Array,
): { width: number; height: number } {
  const norm = format.trim().toLowerCase() === 'jpeg' ? 'jpg' : format.trim().toLowerCase();

  if (norm === 'png') {
    if (
      bytes.length < 33 ||
      bytes[0] !== 0x89 ||
      bytes[1] !== 0x50 ||
      bytes[2] !== 0x4e ||
      bytes[3] !== 0x47 ||
      bytes[4] !== 0x0d ||
      bytes[5] !== 0x0a ||
      bytes[6] !== 0x1a ||
      bytes[7] !== 0x0a
    ) {
      throw new Error('Invalid PNG signature');
    }
    const ihdrLen = readU32BE(bytes, 8);
    if (ihdrLen !== 13 || String.fromCharCode(...bytes.subarray(12, 16)) !== 'IHDR') {
      throw new Error('Invalid PNG IHDR chunk');
    }
    const ihdrCrcActual = readU32BE(bytes, 29);
    const ihdrCrcExpected = crc32Bytes(bytes.subarray(12, 29));
    if (ihdrCrcActual !== ihdrCrcExpected) {
      throw new Error('Corrupted PNG IHDR CRC32');
    }
    return {
      width: readU32BE(bytes, 16),
      height: readU32BE(bytes, 20),
    };
  }

  if (norm === 'jpg') {
    if (
      bytes.length < 16 ||
      bytes[0] !== 0xff ||
      bytes[1] !== 0xd8 ||
      bytes[bytes.length - 2] !== 0xff ||
      bytes[bytes.length - 1] !== 0xd9
    ) {
      throw new Error('Invalid JPEG SOI/EOI markers');
    }
    let pos = 2;
    while (pos + 4 <= bytes.length) {
      if (bytes[pos] !== 0xff) {
        throw new Error('Corrupted JPEG marker stream');
      }
      const marker = bytes[pos + 1];
      if (marker === 0xd9 || marker === 0xda) {
        break;
      }
      const segLen = readU16BE(bytes, pos + 2);
      if (marker === 0xc0 && pos + 9 < bytes.length) {
        return {
          height: readU16BE(bytes, pos + 5),
          width: readU16BE(bytes, pos + 7),
        };
      }
      pos += 2 + segLen;
    }
    throw new Error('Missing JPEG SOF0 dimension marker');
  }

  if (norm === 'svg') {
    const text = new TextDecoder('utf-8', { fatal: true }).decode(bytes);
    const wMatch = /\bwidth="(\d+)"/.exec(text);
    const hMatch = /\bheight="(\d+)"/.exec(text);
    if (!text.includes('<svg') || !text.includes('</svg>') || !wMatch || !hMatch) {
      throw new Error('Invalid SVG root or dimension attributes');
    }
    return {
      width: Number.parseInt(wMatch[1], 10),
      height: Number.parseInt(hMatch[1], 10),
    };
  }

  if (norm === 'webp') {
    if (
      bytes.length < 30 ||
      String.fromCharCode(...bytes.subarray(0, 4)) !== 'RIFF' ||
      String.fromCharCode(...bytes.subarray(8, 12)) !== 'WEBP' ||
      String.fromCharCode(...bytes.subarray(12, 16)) !== 'VP8X'
    ) {
      throw new Error('Invalid WebP RIFF/VP8X header');
    }
    const riffSize = readU32LE(bytes, 4);
    if (riffSize !== bytes.length - 8) {
      throw new Error('WebP RIFF length mismatch');
    }
    const width = 1 + (bytes[24] | (bytes[25] << 8) | (bytes[26] << 16));
    const height = 1 + (bytes[27] | (bytes[28] << 8) | (bytes[29] << 16));
    return { width, height };
  }

  if (norm === 'gif') {
    if (
      bytes.length < 20 ||
      String.fromCharCode(...bytes.subarray(0, 6)) !== 'GIF89a' ||
      bytes[bytes.length - 1] !== 0x3b
    ) {
      throw new Error('Invalid GIF89a header or trailer');
    }
    return {
      width: readU16LE(bytes, 6),
      height: readU16LE(bytes, 8),
    };
  }

  if (norm === 'ico') {
    if (
      bytes.length < 22 ||
      bytes[0] !== 0x00 ||
      bytes[1] !== 0x00 ||
      bytes[2] !== 0x01 ||
      bytes[3] !== 0x00
    ) {
      throw new Error('Invalid ICO ICONDIR header');
    }
    const count = readU16LE(bytes, 4);
    if (count < 1) {
      throw new Error('ICO has zero directory entries');
    }
    let maxW = 0;
    let maxH = 0;
    for (let i = 0; i < count; i += 1) {
      const entryOff = 6 + i * 16;
      const w = bytes[entryOff] === 0 ? 256 : bytes[entryOff];
      const h = bytes[entryOff + 1] === 0 ? 256 : bytes[entryOff + 1];
      const payloadLen = readU32LE(bytes, entryOff + 8);
      const payloadOff = readU32LE(bytes, entryOff + 12);
      const innerDims = decodeImageDimensionsFromBytes(
        'png',
        bytes.subarray(payloadOff, payloadOff + payloadLen),
      );
      if (innerDims.width !== w || innerDims.height !== h) {
        throw new Error('ICO embedded PNG dimensions mismatch directory entry');
      }
      if (w * h >= maxW * maxH) {
        maxW = w;
        maxH = h;
      }
    }
    return { width: maxW, height: maxH };
  }

  throw new Error(`Unsupported format for decoder: ${format}`);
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

interface RealImageVersionSample {
  version: 'head' | 'index' | 'worktree';
  width: number;
  height: number;
  bytes: Uint8Array;
  fingerprint: string;
}

interface SixFormatTriVersionCase {
  format: 'png' | 'jpg' | 'svg' | 'webp' | 'gif' | 'ico';
  mimeType: string;
  filePath: string;
  head: RealImageVersionSample;
  index: RealImageVersionSample;
  worktree: RealImageVersionSample;
}

/** 构造 PNG/JPG/SVG/WebP/GIF/ICO 六类格式各自 HEAD / Index / Working Tree 三版本完全不同的真实可解码样本 */
function buildSixFormatTriVersionSamples(): SixFormatTriVersionCase[] {
  return [
    {
      format: 'png',
      mimeType: 'image/png',
      filePath: 'assets/banner.png',
      head: {
        version: 'head',
        width: 4,
        height: 3,
        bytes: makeValidPng(4, 3, [0x20, 0x60, 0xd0, 0xff]),
        fingerprint: 'sha256:head-png-4x3',
      },
      index: {
        version: 'index',
        width: 8,
        height: 6,
        bytes: makeValidPng(8, 6, [0x16, 0xa3, 0x4a, 0xff]),
        fingerprint: 'sha256:index-png-8x6',
      },
      worktree: {
        version: 'worktree',
        width: 12,
        height: 9,
        bytes: makeValidPng(12, 9, [0xea, 0x58, 0x0c, 0xff]),
        fingerprint: 'sha256:wt-png-12x9',
      },
    },
    {
      format: 'jpg',
      mimeType: 'image/jpeg',
      filePath: 'assets/photo.jpg',
      head: {
        version: 'head',
        width: 6,
        height: 5,
        bytes: makeValidBaselineJpeg(6, 5, 1),
        fingerprint: 'sha256:head-jpg-6x5',
      },
      index: {
        version: 'index',
        width: 12,
        height: 10,
        bytes: makeValidBaselineJpeg(12, 10, 2),
        fingerprint: 'sha256:index-jpg-12x10',
      },
      worktree: {
        version: 'worktree',
        width: 20,
        height: 16,
        bytes: makeValidBaselineJpeg(20, 16, 3),
        fingerprint: 'sha256:wt-jpg-20x16',
      },
    },
    {
      format: 'svg',
      mimeType: 'image/svg+xml',
      filePath: 'assets/icon.svg',
      head: {
        version: 'head',
        width: 16,
        height: 16,
        bytes: makeValidSvgBytes(16, 16, 'head', '#2563eb'),
        fingerprint: 'sha256:head-svg-16x16',
      },
      index: {
        version: 'index',
        width: 24,
        height: 20,
        bytes: makeValidSvgBytes(24, 20, 'index', '#16a34a'),
        fingerprint: 'sha256:index-svg-24x20',
      },
      worktree: {
        version: 'worktree',
        width: 36,
        height: 28,
        bytes: makeValidSvgBytes(36, 28, 'worktree', '#ea580c'),
        fingerprint: 'sha256:wt-svg-36x28',
      },
    },
    {
      format: 'webp',
      mimeType: 'image/webp',
      filePath: 'assets/hero.webp',
      head: {
        version: 'head',
        width: 4,
        height: 4,
        bytes: makeValidVp8lWebp(4, 4, 0x30),
        fingerprint: 'sha256:head-webp-4x4',
      },
      index: {
        version: 'index',
        width: 8,
        height: 6,
        bytes: makeValidVp8lWebp(8, 6, 0x60),
        fingerprint: 'sha256:index-webp-8x6',
      },
      worktree: {
        version: 'worktree',
        width: 16,
        height: 12,
        bytes: makeValidVp8lWebp(16, 12, 0x90),
        fingerprint: 'sha256:wt-webp-16x12',
      },
    },
    {
      format: 'gif',
      mimeType: 'image/gif',
      filePath: 'assets/spinner.gif',
      head: {
        version: 'head',
        width: 3,
        height: 2,
        bytes: makeValidGif(3, 2, [0x00, 0x00, 0x00], [0x25, 0x63, 0xeb]),
        fingerprint: 'sha256:head-gif-3x2',
      },
      index: {
        version: 'index',
        width: 6,
        height: 4,
        bytes: makeValidGif(6, 4, [0x10, 0x20, 0x30], [0x16, 0xa3, 0x4a]),
        fingerprint: 'sha256:index-gif-6x4',
      },
      worktree: {
        version: 'worktree',
        width: 10,
        height: 7,
        bytes: makeValidGif(10, 7, [0x20, 0x10, 0x40], [0xea, 0x58, 0x0c]),
        fingerprint: 'sha256:wt-gif-10x7',
      },
    },
    {
      format: 'ico',
      mimeType: 'image/x-icon',
      filePath: 'assets/favicon.ico',
      head: {
        version: 'head',
        width: 16,
        height: 16,
        bytes: makeValidIco([[16, 16, [0x25, 0x63, 0xeb, 0xff]]]),
        fingerprint: 'sha256:head-ico-16x16',
      },
      index: {
        version: 'index',
        width: 32,
        height: 32,
        bytes: makeValidIco([
          [16, 16, [0x25, 0x63, 0xeb, 0xff]],
          [32, 32, [0x16, 0xa3, 0x4a, 0xff]],
        ]),
        fingerprint: 'sha256:index-ico-32x32',
      },
      worktree: {
        version: 'worktree',
        width: 48,
        height: 48,
        bytes: makeValidIco([
          [16, 16, [0x25, 0x63, 0xeb, 0xff]],
          [24, 24, [0x7c, 0x3a, 0xed, 0xff]],
          [48, 48, [0xea, 0x58, 0x0c, 0xff]],
        ]),
        fingerprint: 'sha256:wt-ico-48x48',
      },
    },
  ];
}

/** 校验实际渲染 Blob 字节与真实解码尺寸均严格匹配预期版本来源（即便 DTO 元数据一致也能抓出换图/错图） */
async function verifyRenderedBlobMatchesSource(params: {
  format: string;
  renderedBlob: Blob;
  expectedSample: RealImageVersionSample;
  expectedMime: string;
}): Promise<void> {
  const { format, renderedBlob, expectedSample, expectedMime } = params;
  if (renderedBlob.type !== expectedMime) {
    throw new Error(
      `Rendered Blob MIME mismatch: expected ${expectedMime}, got ${renderedBlob.type}`,
    );
  }
  const actualBytes = new Uint8Array(await renderedBlob.arrayBuffer());
  const decodedDims = decodeImageDimensionsFromBytes(format, actualBytes);
  if (
    decodedDims.width !== expectedSample.width ||
    decodedDims.height !== expectedSample.height
  ) {
    throw new Error(
      `Decoded image dimensions mismatch for ${expectedSample.version}: expected ${expectedSample.width}x${expectedSample.height}, got ${decodedDims.width}x${decodedDims.height}`,
    );
  }
  if (!bytesEqual(actualBytes, expectedSample.bytes)) {
    throw new Error(
      `Rendered image bytes mismatch for ${expectedSample.version} (${expectedSample.fingerprint})`,
    );
  }
}

// ── 与 ImageDiff.svelte / DiffViewer.svelte / MetadataDiff.svelte 对齐的契约类型 ──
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

interface ImagePreviewPayloadMetadata {
  repoId?: string;
  basis?: DiffBasis;
  side?: 'old' | 'new';
  fingerprint?: string;
  previewHandle?: string;
  format?: string;
  width?: number;
  height?: number;
  byteSize?: number;
}

interface ResolvePreviewResult {
  bytes: Uint8Array | ArrayBuffer;
  mimeType?: string;
  contentType?: string;
  metadata?: ImagePreviewPayloadMetadata;
}

type ImagePreviewSourceInput = ResolvePreviewResult | string;

type ImagePreviewResolver = (
  ctx: ImagePreviewRequestContext,
) => Promise<ResolvePreviewResult | null>;

type ImagePreviewReleaser = (
  previewHandle: string,
  ctx?: { repoId?: string },
) => void | Promise<void>;

interface SvgSecurityValidationResult {
  safe: boolean;
  reason: string | null;
  violations: string[];
}

interface ImagePreviewAuditResult {
  safe: boolean;
  failureKind: 'blocked' | 'error' | null;
  reason: string | null;
  violations: string[];
  canonicalMime: string | null;
  sanitizedBytes: Uint8Array | null;
}

interface ImageDeltaSummary {
  changeKind: 'modified' | 'added' | 'deleted' | 'empty';
  byteDelta: number | null;
  byteDeltaPercent: number | null;
  byteDeltaText: string;
  dimensionChangeText: string;
}

interface ImageDiffClientProps {
  diff: DiffResponse;
  resolvePreview?: ImagePreviewResolver;
  releasePreview?: ImagePreviewReleaser;
  previewSources?: Readonly<Record<string, ImagePreviewSourceInput>>;
}

interface ImagePreviewSideState {
  side: 'old' | 'new';
  status: 'missing' | 'idle' | 'loading' | 'ready' | 'blocked' | 'error';
  metadata: ImageSideMetadata | null;
  src: string | null;
  errorMessage: string | null;
  securityViolations: string[];
  previewHandle: string | null;
  fingerprint: string | null;
}

interface ImagePreviewSessionState {
  activeContext: {
    repoId: string;
    repoPath: string;
    basis: DiffBasis;
    stateVersion: number;
    indexVersion: number;
    sourceFingerprint: string;
  } | null;
  oldSide: ImagePreviewSideState;
  newSide: ImagePreviewSideState;
  generation: number;
  activeHandles: string[];
  releasedHandles: string[];
  revokedObjectUrls: string[];
  droppedStaleCount: number;
  lastDroppedReason: string | null;
  disposed: boolean;
}

interface ImagePreviewSessionManager {
  getState(): ImagePreviewSessionState;
  subscribe(listener: (state: ImagePreviewSessionState) => void): () => void;
  sync(
    diff: DiffResponse | null,
    previewSources?: Readonly<Record<string, ImagePreviewSourceInput>>,
  ): Promise<void>;
  markImageLoadError(
    side: 'old' | 'new',
    previewHandle: string | null,
    reason?: string,
  ): void;
  releaseAll(): Promise<void>;
  dispose(): Promise<void>;
}

interface DiffViewerStateLike {
  activeDiff: DiffResponse | null;
  droppedStaleCount: number;
  lastDroppedReason: string | null;
  releasedPreviewHandles: string[];
}

interface DiffViewerControllerLike {
  getState(): DiffViewerStateLike;
  setTarget(
    target: {
      repoId: string;
      repoPath: string;
      displayPath?: string;
      stateVersion: number;
      indexVersion: number;
    } | null,
    options?: { basis?: DiffBasis; ignoreWhitespace?: boolean; autoFetch?: boolean },
  ): Promise<DiffResponse | null>;
  setBasis(basis: DiffBasis): Promise<DiffResponse | null>;
  applyExternalResponse(response: DiffResponse): { valid: boolean; reason: string | null };
  markPreviewHandlesHandedOff(diff: DiffResponse): void;
  releasePreviewHandle(previewHandle: string, ctx?: { repoId?: string }): Promise<void>;
  dispose(): void;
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
  oldPath: string | null;
  newPath: string | null;
  displayPath: string;
  contentIdentical: boolean;
  tags: string[];
}

// ── 读取被测模块导出函数与常量 ──
const SUPPORTED_IMAGE_FORMATS = readModuleExport<readonly string[]>(
  ImageDiffModule,
  'SUPPORTED_IMAGE_FORMATS',
);
const isSupportedImageFormat = readModuleExport<(format: string) => boolean>(
  ImageDiffModule,
  'isSupportedImageFormat',
);
const sanitizeOrValidateSvgPayload = readModuleExport<
  (rawSvg: string) => SvgSecurityValidationResult
>(ImageDiffModule, 'sanitizeOrValidateSvgPayload');
const auditImagePreviewPayload = readModuleExport<
  (
    payload: ResolvePreviewResult,
    expectedFormat: string,
    expectedCtx?: Partial<ImagePreviewRequestContext>,
  ) => ImagePreviewAuditResult
>(ImageDiffModule, 'auditImagePreviewPayload');
const isSafeImagePreviewSource = readModuleExport<
  (src: string, format?: string) => { safe: boolean; reason: string | null }
>(ImageDiffModule, 'isSafeImagePreviewSource');
const formatImageByteDelta = readModuleExport<
  (
    oldBytes: number | null,
    newBytes: number | null,
  ) => { delta: number | null; percent: number | null; text: string }
>(ImageDiffModule, 'formatImageByteDelta');
const computeImageDeltaSummary = readModuleExport<
  (imageDiff: ImageDiffMetadata | null) => ImageDeltaSummary
>(ImageDiffModule, 'computeImageDeltaSummary');
const defaultReleaseImagePreview = readModuleExport<
  (previewHandle: string, ctx?: { repoId?: string }) => Promise<void>
>(ImageDiffModule, 'defaultReleaseImagePreview');
const createImagePreviewSessionManager = readModuleExport<
  (options?: {
    resolvePreview?: ImagePreviewResolver;
    releasePreview?: ImagePreviewReleaser;
    createObjectUrl?: (blob: Blob) => string;
    revokeObjectUrl?: (url: string) => void;
  }) => ImagePreviewSessionManager
>(ImageDiffModule, 'createImagePreviewSessionManager');

const createDiffViewerController = readModuleExport<
  (options?: {
    fetcher?: (request: DiffRequest) => Promise<DiffResponse>;
    releasePreview?: ImagePreviewReleaser;
    initialBasis?: DiffBasis;
  }) => DiffViewerControllerLike
>(DiffViewerModule, 'createDiffViewerController');
const extractDiffPreviewHandles = readModuleExport<
  (diff: DiffResponse | null) => string[]
>(DiffViewerModule, 'extractDiffPreviewHandles');
const diffViewerIsPureMetadataDiff = readModuleExport<(diff: DiffResponse) => boolean>(
  DiffViewerModule,
  'isPureMetadataDiff',
);
const diffViewerIsCompoundPureMetadataDiff = readModuleExport<(diff: DiffResponse) => boolean>(
  DiffViewerModule,
  'isCompoundPureMetadataDiff',
);
const buildDiffHeaderMeta = readModuleExport<
  (diff: DiffResponse) => {
    title: string;
    displayPath: string;
    kindLabel: string;
    renameText: string | null;
    modeChangeText: string | null;
    hasModeChange: boolean;
    hasRename: boolean;
  }
>(DiffViewerModule, 'buildDiffHeaderMeta');

const formatGitModeLabel = readModuleExport<(mode: string | null) => string>(
  MetadataDiffModule,
  'formatGitModeLabel',
);
const describeMetadataChange = readModuleExport<
  (diff: DiffResponse) => MetadataChangeDescription
>(MetadataDiffModule, 'describeMetadataChange');
const metadataIsPureMetadataDiff = readModuleExport<(diff: DiffResponse) => boolean>(
  MetadataDiffModule,
  'isPureMetadataDiff',
);
const metadataIsCompoundPureMetadataDiff = readModuleExport<(diff: DiffResponse) => boolean>(
  MetadataDiffModule,
  'isCompoundPureMetadataDiff',
);
const formatByteSize = readModuleExport<(bytes: number) => string>(
  UnifiedDiffModule,
  'formatByteSize',
);

/** 构造图片 DiffResponse 测试夹具 */
function makeImageDiffResponse(overrides: Partial<DiffResponse> = {}): DiffResponse {
  const defaultOld = makeValidPng(4, 3, [0x20, 0x60, 0xd0, 0xff]);
  const defaultNew = makeValidPng(8, 6, [0x16, 0xa3, 0x4a, 0xff]);
  const defaultImageDiff: ImageDiffMetadata = {
    oldSide: {
      fingerprint: 'sha256:old-png-v1',
      previewHandle: 'preview://repo-10f2/v1-1/old/1',
      width: 4,
      height: 3,
      byteSize: defaultOld.byteLength,
      format: 'png',
    },
    newSide: {
      fingerprint: 'sha256:new-png-v2',
      previewHandle: 'preview://repo-10f2/v1-1/new/2',
      width: 8,
      height: 6,
      byteSize: defaultNew.byteLength,
      format: 'png',
    },
  };

  return {
    repoId: 'repo-10f2',
    repoPath: 'assets/logo.png',
    displayPath: 'assets/logo.png',
    basis: 'Unstaged',
    kind: 'Image',
    stateVersion: 1,
    indexVersion: 1,
    requestId: 'req-img-1',
    ignoreWhitespace: false,
    sourceFingerprint: 'sha256:img-diff-fp-1',
    totalLines: 0,
    totalBytes: defaultNew.byteLength,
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
    imageDiff: defaultImageDiff,
    ...overrides,
  };
}

/** 构造元数据（ModeOnly / RenameOnly / 复合 / 混合）DiffResponse 测试夹具 */
function makeMetadataDiffResponse(overrides: Partial<DiffResponse> = {}): DiffResponse {
  return {
    repoId: 'repo-10f2',
    repoPath: 'scripts/deploy.sh',
    displayPath: 'scripts/deploy.sh',
    basis: 'Unstaged',
    kind: 'ModeOnly',
    stateVersion: 3,
    indexVersion: 2,
    requestId: 'req-meta-1',
    ignoreWhitespace: false,
    sourceFingerprint: 'sha256:meta-diff-fp-1',
    totalLines: 0,
    totalBytes: 0,
    maxLineChars: 0,
    summaryOnly: false,
    truncatedReasons: [],
    oldMode: '100644',
    newMode: '100755',
    oldPath: 'scripts/deploy.sh',
    newPath: 'scripts/deploy.sh',
    hunkCount: 0,
    chunkIndex: 0,
    totalChunks: 1,
    offsetLines: 0,
    offsetBytes: 0,
    lines: [],
    chunks: [],
    contentText: null,
    imageDiff: null,
    ...overrides,
  };
}

/** 创建可控 Object URL 工厂以便校验渲染 Blob 实际字节与 1:1 回收 */
function createTrackingObjectUrlFactory() {
  let seq = 0;
  const blobsByUrl = new Map<string, Blob>();
  const createdUrls: string[] = [];
  const revokedUrls: string[] = [];

  const createObjectUrl = (blob: Blob): string => {
    seq += 1;
    const url = `blob:turret-audited/${seq}`;
    blobsByUrl.set(url, blob);
    createdUrls.push(url);
    return url;
  };

  const revokeObjectUrl = (url: string): void => {
    revokedUrls.push(url);
  };

  return {
    createObjectUrl,
    revokeObjectUrl,
    blobsByUrl,
    createdUrls,
    revokedUrls,
  };
}

// ── 客户端真实挂载（Svelte 5 mount + Custom Renderer）无 DOM 内存宿主 ──
interface TestFragmentNode {
  kind: 'fragment';
  parent: TestParentNode | null;
  children: TestChildNode[];
}

interface TestElementNode {
  kind: 'element';
  tag: string;
  parent: TestParentNode | null;
  children: TestChildNode[];
  attributes: Map<string, string>;
  listeners: Map<string, Set<(...args: unknown[]) => unknown>>;
}

interface TestTextNode {
  kind: 'text';
  parent: TestParentNode | null;
  text: string;
}

interface TestCommentNode {
  kind: 'comment';
  parent: TestParentNode | null;
  text: string;
}

type TestParentNode = TestFragmentNode | TestElementNode;
type TestChildNode = TestElementNode | TestTextNode | TestCommentNode;
type TestNode = TestFragmentNode | TestChildNode;

const CUSTOM_RENDERER_SPEC = '__test_image_diff_custom_renderer__';

function createInMemorySvelteRenderer() {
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
      return {
        kind: 'element',
        tag: name,
        parent: null,
        children: [],
        attributes: new Map(),
        listeners: new Map(),
      };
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
      if (value === null || value === undefined || (key === 'disabled' && value === false)) {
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
      let set = target.listeners.get(type);
      if (!set) {
        set = new Set();
        target.listeners.set(type, set);
      }
      set.add(handler);
    },
    removeEventListener(
      target: TestElementNode,
      type: string,
      handler: (...args: unknown[]) => unknown,
    ): void {
      target.listeners.get(type)?.delete(handler);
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

  function dispatchEvent(el: TestElementNode, type: string): void {
    const handlers = el.listeners.get(type);
    if (!handlers || handlers.size === 0) {
      throw new Error(
        `Expected "${type}" listener on element data-testid="${el.attributes.get('data-testid') ?? el.tag}"`,
      );
    }
    for (const handler of [...handlers]) {
      handler({ target: el, currentTarget: el });
    }
    flushSync();
  }

  return {
    renderer,
    createHostRoot: () => renderer.createElement('div'),
    findByTestId,
    dispatchEvent,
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
      if (ch === '\'' || ch === '"') {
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
  body = body.replace(/^export\s+((?:async\s+)?function|const|let)\b/gm, '$1');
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

async function compileClientImageDiffForMount(
  renderer: ReturnType<typeof createInMemorySvelteRenderer>['renderer'],
): Promise<Component<ImageDiffClientProps, Record<string, never>>> {
  const internalClientSpec = ['svelte', 'internal', 'client'].join('/');
  const svelteInternalClient: unknown = await import(internalClientSpec);

  const imageDiffSource = fs.readFileSync(
    path.join(REPO_ROOT, 'src/components/diff-viewer/ImageDiff.svelte'),
    'utf8',
  );
  const compiled = compile(imageDiffSource, {
    filename: 'ImageDiff.svelte',
    generate: 'client',
    dev: false,
    discloseVersion: false,
    experimental: {
      customRenderer: CUSTOM_RENDERER_SPEC,
    },
  });

  const deps: Record<string, unknown> = {
    [CUSTOM_RENDERER_SPEC]: { default: renderer },
    'svelte/internal/client': svelteInternalClient,
    svelte: svelteRuntime,
    '$lib/ipc': ipcModule,
    './UnifiedDiff.svelte': {
      formatByteSize,
    },
    './imagePreviewModel': ImagePreviewModelModule,
    './imagePreviewEncoding': ImagePreviewEncodingModule,
    './imagePreviewAudit': ImagePreviewAuditModule,
    './imagePreviewSessionSupport': ImagePreviewSessionSupportModule,
    './imagePreviewSession': ImagePreviewSessionModule,
  };

  const factory = new Function(
    '__require',
    rewriteCompiledClientModuleToFactory(compiled.js.code),
  ) as (req: (spec: string) => unknown) => unknown;
  const compiledComponent: unknown = factory((spec) => {
    if (!Object.prototype.hasOwnProperty.call(deps, spec)) {
      throw new Error(`Missing test dependency for compiled ImageDiff: "${spec}"`);
    }
    return deps[spec];
  });
  if (typeof compiledComponent !== 'function') {
    throw new Error('Expected compiled client ImageDiff default export to be a component function');
  }
  return compiledComponent as Component<ImageDiffClientProps, Record<string, never>>;
}

afterEach(() => {
  setIpcTransportAdapter(null);
});

describe('10F.2 六类图片真实二进制解码与 Staged/Unstaged 双基准四侧对比（P0-10 / a15）', () => {
  it('SUPPORTED_IMAGE_FORMATS 与 isSupportedImageFormat 完整覆盖 PNG/JPG/JPEG/SVG/WebP/GIF/ICO 并拒绝非白名单格式', () => {
    expect([...SUPPORTED_IMAGE_FORMATS]).toEqual([
      'png',
      'jpg',
      'jpeg',
      'svg',
      'webp',
      'gif',
      'ico',
    ]);

    for (const fmt of ['png', 'PNG', 'jpg', 'JPG', 'jpeg', 'JPEG', 'svg', 'SVG', 'webp', 'gif', 'ico']) {
      expect(isSupportedImageFormat(fmt)).toBe(true);
    }

    for (const unsupported of ['', '   ', 'bmp', 'tiff', 'psd', 'heic', 'html', 'exe']) {
      expect(isSupportedImageFormat(unsupported)).toBe(false);
    }
  });

  it('六类格式准备 HEAD / Index / Working Tree 三套真实可解码不同尺寸与字节样本，验证双基准四侧真实渲染字节与尺寸', async () => {
    const cases = buildSixFormatTriVersionSamples();
    expect(cases).toHaveLength(6);

    for (const item of cases) {
      // 先验证三版本样本本身真实可解码、像素尺寸与原始字节两两不同
      const headDims = decodeImageDimensionsFromBytes(item.format, item.head.bytes);
      const indexDims = decodeImageDimensionsFromBytes(item.format, item.index.bytes);
      const wtDims = decodeImageDimensionsFromBytes(item.format, item.worktree.bytes);

      expect(headDims).toEqual({ width: item.head.width, height: item.head.height });
      expect(indexDims).toEqual({ width: item.index.width, height: item.index.height });
      expect(wtDims).toEqual({ width: item.worktree.width, height: item.worktree.height });
      expect(headDims).not.toEqual(indexDims);
      expect(indexDims).not.toEqual(wtDims);
      expect(headDims).not.toEqual(wtDims);
      expect(bytesEqual(item.head.bytes, item.index.bytes)).toBe(false);
      expect(bytesEqual(item.index.bytes, item.worktree.bytes)).toBe(false);
      expect(bytesEqual(item.head.bytes, item.worktree.bytes)).toBe(false);

      const basisPairs: Array<{
        basis: DiffBasis;
        oldSample: RealImageVersionSample;
        newSample: RealImageVersionSample;
      }> = [
        { basis: 'Staged', oldSample: item.head, newSample: item.index },
        { basis: 'Unstaged', oldSample: item.index, newSample: item.worktree },
      ];

      for (const pair of basisPairs) {
        const oldHandle = `preview://repo-10f2/${pair.basis.toLowerCase()}/old/${item.format}`;
        const newHandle = `preview://repo-10f2/${pair.basis.toLowerCase()}/new/${item.format}`;
        const payloadByHandle = new Map<string, ResolvePreviewResult>([
          [
            oldHandle,
            {
              bytes: pair.oldSample.bytes,
              contentType: item.mimeType,
              metadata: {
                repoId: 'repo-10f2',
                basis: pair.basis,
                side: 'old',
                fingerprint: pair.oldSample.fingerprint,
                previewHandle: oldHandle,
                format: item.format,
                width: pair.oldSample.width,
                height: pair.oldSample.height,
                byteSize: pair.oldSample.bytes.byteLength,
              },
            },
          ],
          [
            newHandle,
            {
              bytes: pair.newSample.bytes,
              contentType: item.mimeType,
              metadata: {
                repoId: 'repo-10f2',
                basis: pair.basis,
                side: 'new',
                fingerprint: pair.newSample.fingerprint,
                previewHandle: newHandle,
                format: item.format,
                width: pair.newSample.width,
                height: pair.newSample.height,
                byteSize: pair.newSample.bytes.byteLength,
              },
            },
          ],
        ]);

        const diff = makeImageDiffResponse({
          repoPath: item.filePath,
          displayPath: item.filePath,
          basis: pair.basis,
          sourceFingerprint: `sha256:${pair.basis}:${item.format}`,
          imageDiff: {
            oldSide: {
              fingerprint: pair.oldSample.fingerprint,
              previewHandle: oldHandle,
              width: pair.oldSample.width,
              height: pair.oldSample.height,
              byteSize: pair.oldSample.bytes.byteLength,
              format: item.format,
            },
            newSide: {
              fingerprint: pair.newSample.fingerprint,
              previewHandle: newHandle,
              width: pair.newSample.width,
              height: pair.newSample.height,
              byteSize: pair.newSample.bytes.byteLength,
              format: item.format,
            },
          },
        });

        // 1. 异步 resolvePreview -> 审计字节 -> createObjectURL -> 反向解包校验实际渲染 Blob 字节与像素尺寸
        const urlTracker = createTrackingObjectUrlFactory();
        const manager = createImagePreviewSessionManager({
          resolvePreview: async (ctx) => payloadByHandle.get(ctx.previewHandle) ?? null,
          releasePreview: () => undefined,
          createObjectUrl: urlTracker.createObjectUrl,
          revokeObjectUrl: urlTracker.revokeObjectUrl,
        });
        await manager.sync(diff);

        const state = manager.getState();
        expect(state.oldSide.status).toBe('ready');
        expect(state.newSide.status).toBe('ready');
        expect(state.oldSide.src).not.toBeNull();
        expect(state.newSide.src).not.toBeNull();
        expect(state.oldSide.src).not.toBe(state.newSide.src);

        const oldBlob = urlTracker.blobsByUrl.get(state.oldSide.src!);
        const newBlob = urlTracker.blobsByUrl.get(state.newSide.src!);
        expect(oldBlob).toBeDefined();
        expect(newBlob).toBeDefined();

        await verifyRenderedBlobMatchesSource({
          format: item.format,
          renderedBlob: oldBlob!,
          expectedSample: pair.oldSample,
          expectedMime: item.mimeType,
        });
        await verifyRenderedBlobMatchesSource({
          format: item.format,
          renderedBlob: newBlob!,
          expectedSample: pair.newSample,
          expectedMime: item.mimeType,
        });
        await manager.dispose();
        expect(urlTracker.revokedUrls).toEqual(urlTracker.createdUrls);

        // 2. SSR 渲染核对元信息与双侧不同已审计载荷且无伪造文本 Hunk
        const rendered = render(ImageDiff, {
          props: {
            diff,
            previewSources: {
              [oldHandle]: payloadByHandle.get(oldHandle)!,
              [newHandle]: payloadByHandle.get(newHandle)!,
            },
          },
        });

        const rootTag = extractTagByTestId(rendered.body, 'image-diff-viewer');
        expect(rootTag).toContain(`data-basis="${pair.basis}"`);
        expect(rootTag).toContain('data-change-kind="modified"');
        expect(rendered.body).toContain(
          `${item.format.toUpperCase()} · ${pair.oldSample.width} × ${pair.oldSample.height} · ${formatByteSize(pair.oldSample.bytes.byteLength)}`,
        );
        expect(rendered.body).toContain(
          `${item.format.toUpperCase()} · ${pair.newSample.width} × ${pair.newSample.height} · ${formatByteSize(pair.newSample.bytes.byteLength)}`,
        );

        const oldImgTag = extractTagByTestId(rendered.body, 'image-diff-img-old');
        const newImgTag = extractTagByTestId(rendered.body, 'image-diff-img-new');
        expect(oldImgTag).toContain('referrerpolicy="no-referrer"');
        expect(newImgTag).toContain('referrerpolicy="no-referrer"');
        const oldSrcMatch = /src="([^"]+)"/.exec(oldImgTag);
        const newSrcMatch = /src="([^"]+)"/.exec(newImgTag);
        expect(oldSrcMatch?.[1]).toBeTruthy();
        expect(newSrcMatch?.[1]).toBeTruthy();
        expect(oldSrcMatch?.[1]).not.toBe(newSrcMatch?.[1]);
        expect(rendered.body).not.toContain('data-testid="diff-hunk-header"');
        expect(rendered.body).not.toContain('data-testid="diff-line-row"');
      }
    }
  });

  it('故障注入（P0-10）：保持 DTO 元数据（尺寸/指纹/体积）完全一致、仅交换底层字节或句柄，真实字节解码断言必定捕获错图', async () => {
    const pngCase = buildSixFormatTriVersionSamples().find((c) => c.format === 'png')!;
    const oldHandle = 'preview://repo-10f2/fi/old/png';
    const newHandle = 'preview://repo-10f2/fi/new/png';

    // DTO 元数据 100% 声明正确的 Staged（HEAD 4x3 -> Index 8x6）
    const stagedDiff = makeImageDiffResponse({
      repoPath: pngCase.filePath,
      displayPath: pngCase.filePath,
      basis: 'Staged',
      imageDiff: {
        oldSide: {
          fingerprint: pngCase.head.fingerprint,
          previewHandle: oldHandle,
          width: pngCase.head.width,
          height: pngCase.head.height,
          byteSize: pngCase.head.bytes.byteLength,
          format: 'png',
        },
        newSide: {
          fingerprint: pngCase.index.fingerprint,
          previewHandle: newHandle,
          width: pngCase.index.width,
          height: pngCase.index.height,
          byteSize: pngCase.index.bytes.byteLength,
          format: 'png',
        },
      },
    });

    // 故障注入：DTO 元数据完全未动，仅在底层 resolver 中把 old/new 字节互换（或塞入 Worktree 字节）
    const urlTracker = createTrackingObjectUrlFactory();
    const swappedMgr = createImagePreviewSessionManager({
      resolvePreview: async (ctx) => ({
        bytes: ctx.side === 'old' ? pngCase.index.bytes : pngCase.worktree.bytes,
        mimeType: 'image/png',
      }),
      releasePreview: () => undefined,
      createObjectUrl: urlTracker.createObjectUrl,
      revokeObjectUrl: urlTracker.revokeObjectUrl,
    });
    await swappedMgr.sync(stagedDiff);

    const state = swappedMgr.getState();
    const renderedOldBlob = urlTracker.blobsByUrl.get(state.oldSide.src!)!;
    const renderedNewBlob = urlTracker.blobsByUrl.get(state.newSide.src!)!;

    await expect(
      verifyRenderedBlobMatchesSource({
        format: 'png',
        renderedBlob: renderedOldBlob,
        expectedSample: pngCase.head,
        expectedMime: 'image/png',
      }),
    ).rejects.toThrow(/Decoded image dimensions mismatch/);

    await expect(
      verifyRenderedBlobMatchesSource({
        format: 'png',
        renderedBlob: renderedNewBlob,
        expectedSample: pngCase.index,
        expectedMime: 'image/png',
      }),
    ).rejects.toThrow(/Decoded image dimensions mismatch/);

    await swappedMgr.dispose();
  });

  it('formatImageByteDelta 与 computeImageDeltaSummary 精确计算增减、百分比、尺寸变化与边界情形', () => {
    const inc = formatImageByteDelta(1000, 1500);
    expect(inc.delta).toBe(500);
    expect(inc.percent).toBeCloseTo(50, 5);
    expect(inc.text).toBe('+500 B (+50.0%)');

    const dec = formatImageByteDelta(2048, 1536);
    expect(dec.delta).toBe(-512);
    expect(dec.percent).toBeCloseTo(-25, 5);
    expect(dec.text).toBe('-512 B (-25.0%)');

    const same = formatImageByteDelta(1024, 1024);
    expect(same.delta).toBe(0);
    expect(same.percent).toBe(0);
    expect(same.text).toBe('0 B (0.0%)');

    const fromZero = formatImageByteDelta(0, 256);
    expect(fromZero.delta).toBe(256);
    expect(fromZero.percent).toBeNull();
    expect(fromZero.text).toContain('+256 B');

    expect(formatImageByteDelta(null, 1024)).toEqual({
      delta: 1024,
      percent: null,
      text: '+1.0 KiB（新增）',
    });
    expect(formatImageByteDelta(2048, null)).toEqual({
      delta: -2048,
      percent: null,
      text: '-2.0 KiB（已删除）',
    });
    expect(formatImageByteDelta(null, null)).toEqual({
      delta: null,
      percent: null,
      text: '无体积信息',
    });

    const modSummary = computeImageDeltaSummary({
      oldSide: {
        fingerprint: 'fp-1',
        previewHandle: 'preview://h1',
        width: 100,
        height: 200,
        byteSize: 1000,
        format: 'png',
      },
      newSide: {
        fingerprint: 'fp-2',
        previewHandle: 'preview://h2',
        width: 150,
        height: 180,
        byteSize: 1500,
        format: 'png',
      },
    });
    expect(modSummary.changeKind).toBe('modified');
    expect(modSummary.byteDelta).toBe(500);
    expect(modSummary.byteDeltaPercent).toBeCloseTo(50, 5);
    expect(modSummary.dimensionChangeText).toBe('100 × 200 → 150 × 180 (+50, -20)');

    const sameDim = computeImageDeltaSummary({
      oldSide: {
        fingerprint: 'fp-1',
        previewHandle: 'preview://h1',
        width: 64,
        height: 64,
        byteSize: 1000,
        format: 'png',
      },
      newSide: {
        fingerprint: 'fp-2',
        previewHandle: 'preview://h2',
        width: 64,
        height: 64,
        byteSize: 800,
        format: 'png',
      },
    });
    expect(sameDim.dimensionChangeText).toBe('64 × 64（尺寸未变）');
    expect(computeImageDeltaSummary(null).changeKind).toBe('empty');
  });
});

describe('10F.2 缺侧（新增/删除）与损坏/超限/null previewHandle 错误态（a15）', () => {
  it('新增图片明确标注 Added 与旧侧缺侧说明，绝不伪造旧侧图片', () => {
    const pngBytes = makeValidPng(10, 8, [0x25, 0x63, 0xeb, 0xff]);
    const newHandle = 'preview://repo-10f2/v2-1/new/added-png';
    const addedDiff = makeImageDiffResponse({
      oldPath: null,
      newPath: 'assets/new-badge.png',
      oldMode: null,
      newMode: '100644',
      imageDiff: {
        oldSide: null,
        newSide: {
          fingerprint: 'sha256:added-png',
          previewHandle: newHandle,
          width: 10,
          height: 8,
          byteSize: pngBytes.byteLength,
          format: 'png',
        },
      },
    });

    const rendered = render(ImageDiff, {
      props: {
        diff: addedDiff,
        previewSources: {
          [newHandle]: { bytes: pngBytes, mimeType: 'image/png' },
        },
      },
    });

    expect(extractTagByTestId(rendered.body, 'image-diff-viewer')).toContain(
      'data-change-kind="added"',
    );
    expect(rendered.body).toContain('Added');
    expect(rendered.body).toContain('data-testid="image-diff-missing-old"');
    expect(rendered.body).not.toContain('data-testid="image-diff-img-old"');
    expect(rendered.body).toContain('data-testid="image-diff-img-new"');
  });

  it('删除图片明确标注 Deleted 与新侧缺侧说明，绝不伪造新侧图片', () => {
    const webpBytes = makeValidVp8lWebp(8, 6, 0x44);
    const oldHandle = 'preview://repo-10f2/v2-1/old/deleted-webp';
    const deletedDiff = makeImageDiffResponse({
      oldPath: 'assets/legacy.webp',
      newPath: null,
      oldMode: '100644',
      newMode: null,
      imageDiff: {
        oldSide: {
          fingerprint: 'sha256:deleted-webp',
          previewHandle: oldHandle,
          width: 8,
          height: 6,
          byteSize: webpBytes.byteLength,
          format: 'webp',
        },
        newSide: null,
      },
    });

    const rendered = render(ImageDiff, {
      props: {
        diff: deletedDiff,
        previewSources: {
          [oldHandle]: { bytes: webpBytes, mimeType: 'image/webp' },
        },
      },
    });

    expect(extractTagByTestId(rendered.body, 'image-diff-viewer')).toContain(
      'data-change-kind="deleted"',
    );
    expect(rendered.body).toContain('Deleted');
    expect(rendered.body).toContain('data-testid="image-diff-missing-new"');
    expect(rendered.body).not.toContain('data-testid="image-diff-img-new"');
    expect(rendered.body).toContain('data-testid="image-diff-img-old"');
  });

  it('损坏/超限 previewHandle === null 及坏魔数字节载荷均进入受控错误态，绝不崩溃或伪造文本 Patch', () => {
    const brokenAndOversizedDiff = makeImageDiffResponse({
      summaryOnly: true,
      truncatedReasons: ['MaxBytes'],
      contentText:
        "old: Corrupted 'png' image header (truncated PNG IHDR chunk); preview disabled; new: Image 'png' (15728640 bytes) exceeds preview byte limit (10485760 bytes); preview disabled",
      imageDiff: {
        oldSide: {
          fingerprint: 'sha256:corrupt-old',
          previewHandle: null,
          width: 0,
          height: 0,
          byteSize: 24,
          format: 'png',
        },
        newSide: {
          fingerprint: 'sha256:oversized-new',
          previewHandle: null,
          width: 8192,
          height: 8192,
          byteSize: 15_728_640,
          format: 'png',
        },
      },
    });

    const rendered = render(ImageDiff, {
      props: {
        diff: brokenAndOversizedDiff,
      },
    });

    expect(rendered.body).toContain('data-testid="image-diff-side-error-old"');
    expect(rendered.body).toContain('data-testid="image-diff-side-error-new"');
    expect(rendered.body).toContain('truncated PNG IHDR chunk');
    expect(rendered.body).toContain('exceeds preview byte limit');
    expect(rendered.body).toContain('8192 × 8192');
    expect(rendered.body).not.toContain('data-testid="image-diff-img-old"');
    expect(rendered.body).not.toContain('data-testid="image-diff-img-new"');
    expect(rendered.body).not.toContain('data-testid="diff-hunk-header"');
    expect(rendered.body).not.toContain('data-testid="diff-line-row"');

    // 单字节/伪造字节载荷必须被魔数校验拒绝
    const badMagic = auditImagePreviewPayload(
      { bytes: new Uint8Array([0x00]), mimeType: 'image/png' },
      'png',
    );
    expect(badMagic.safe).toBe(false);
    expect(badMagic.failureKind).toBe('error');
    expect(badMagic.violations).toContain('invalid_image_magic');
  });
});

describe('10F.2 SVG 实际字节安全审计与严禁放行未审计 blob: 字符串（P1-08 / a15）', () => {
  it('sanitizeOrValidateSvgPayload 放行标准安全 SVG 并拦截全部脚本、事件、实体、相对 CSS url() 与转义绕过载荷', () => {
    const safeSvg =
      '<?xml version="1.0" encoding="UTF-8"?>' +
      '<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="100%" height="100%" viewBox="0 0 64 64">' +
      '<defs><linearGradient id="g1"><stop offset="0%" stop-color="#fff"/></linearGradient></defs>' +
      '<rect width="64" height="64" fill="url(#g1)"/>' +
      '<use xlink:href="#g1"/>' +
      '</svg>';

    const safeResult = sanitizeOrValidateSvgPayload(safeSvg);
    expect(safeResult.safe).toBe(true);
    expect(safeResult.reason).toBeNull();
    expect(safeResult.violations).toEqual([]);

    const maliciousCases: Array<{ label: string; payload: string; expectedViolation: string }> = [
      {
        label: '内联 script 标签',
        payload: '<svg><script>alert(1)</script></svg>',
        expectedViolation: 'forbidden_script_tag',
      },
      {
        label: '事件处理器 onload=',
        payload: '<svg onload="alert(1)"><rect width="10" height="10"/></svg>',
        expectedViolation: 'forbidden_event_handler',
      },
      {
        label: 'javascript: 协议',
        payload: '<svg><a href="javascript:alert(1)"><rect/></a></svg>',
        expectedViolation: 'forbidden_javascript_protocol',
      },
      {
        label: 'vbscript: 协议',
        payload: '<svg><a xlink:href="vbscript:msgbox(1)"><rect/></a></svg>',
        expectedViolation: 'forbidden_vbscript_protocol',
      },
      {
        label: 'data:text/html 嵌入',
        payload: '<svg><a href="data:text/html,<b>x</b>"><rect/></a></svg>',
        expectedViolation: 'forbidden_data_html',
      },
      {
        label: 'foreignObject 标签',
        payload: '<svg><foreignObject width="20" height="20"><div>x</div></foreignObject></svg>',
        expectedViolation: 'forbidden_foreign_object',
      },
      {
        label: 'DTD ENTITY 注入',
        payload: '<!DOCTYPE svg [<!ENTITY xxe SYSTEM "file:///etc/passwd">]><svg>&xxe;</svg>',
        expectedViolation: 'forbidden_dtd_entity',
      },
      {
        label: 'http:// 外链资源',
        payload: '<svg><image href="http://evil.example/leak.png"/></svg>',
        expectedViolation: 'forbidden_http_url',
      },
      {
        label: 'https:// 外链资源',
        payload: '<svg><image xlink:href="https://evil.example/leak.png"/></svg>',
        expectedViolation: 'forbidden_http_url',
      },
      {
        label: '协议相对 // 外链',
        payload: '<svg><image href="//evil.example/leak.png"/></svg>',
        expectedViolation: 'forbidden_protocol_relative_url',
      },
      {
        label: 'CSS url(http://...)',
        payload: '<svg><rect style="fill: url(http://evil.example/p.svg#g)"/></svg>',
        expectedViolation: 'forbidden_css_external_url',
      },
      {
        label: 'CSS url(//...)',
        payload: '<svg><rect style="fill: url(//evil.example/p.svg#g)"/></svg>',
        expectedViolation: 'forbidden_css_external_url',
      },
      {
        label: 'CSS 相对路径 url(sprite.svg#g) 外链（P1-08）',
        payload: '<svg><rect style="fill: url(sprite.svg#g)"/></svg>',
        expectedViolation: 'forbidden_css_external_url',
      },
      {
        label: 'CSS 相对路径 url(./tracker.png) 外链（P1-08）',
        payload: '<svg><style>.a { background: url("./tracker.png"); }</style><rect/></svg>',
        expectedViolation: 'forbidden_css_external_url',
      },
      {
        label: 'CSS 反斜杠十六进制转义 @import 绕过（P1-08）',
        payload: '<svg><style>@\\69mport "leak.css";</style><rect/></svg>',
        expectedViolation: 'forbidden_css_import',
      },
      {
        label: 'CSS @import',
        payload: '<svg><style>@import "https://evil.example/a.css";</style></svg>',
        expectedViolation: 'forbidden_css_import',
      },
      {
        label: 'animate 篡改 href 属性',
        payload: '<svg><a><animate attributeName="href" to="javascript:alert(1)"/></a></svg>',
        expectedViolation: 'forbidden_animation_attribute',
      },
      {
        label: 'xml-stylesheet 外链',
        payload: '<?xml-stylesheet type="text/css" href="evil.css"?><svg><rect/></svg>',
        expectedViolation: 'forbidden_xml_stylesheet',
      },
      {
        label: 'iframe 嵌入',
        payload: '<svg><iframe src="https://evil.example"></iframe></svg>',
        expectedViolation: 'forbidden_iframe_tag',
      },
      {
        label: 'object 嵌入',
        payload: '<svg><object data="https://evil.example/a"></object></svg>',
        expectedViolation: 'forbidden_object_tag',
      },
      {
        label: 'embed 嵌入',
        payload: '<svg><embed src="https://evil.example/a"/></svg>',
        expectedViolation: 'forbidden_embed_tag',
      },
      {
        label: '非本地片段相对外链 href',
        payload: '<svg><use href="external-sprite.svg#icon"/></svg>',
        expectedViolation: 'forbidden_external_href',
      },
      {
        label: '字符实体编码绕过 javascript:',
        payload: '<svg><a href="&#x6a;avascript:alert(1)"><rect/></a></svg>',
        expectedViolation: 'forbidden_javascript_protocol',
      },
    ];

    for (const tc of maliciousCases) {
      const res = sanitizeOrValidateSvgPayload(tc.payload);
      expect(res.safe, `Expected malicious SVG (${tc.label}) to be rejected`).toBe(false);
      expect(res.reason).toBeTruthy();
      expect(res.violations).toContain(tc.expectedViolation);
    }
  });

  it('严禁放行未经实际字节审计的裸 blob: 字符串，仅接受通过字节魔数/SVG 审计的安全来源（P1-08）', async () => {
    const validPng = makeValidPng(4, 3, [0x11, 0x22, 0x33, 0xff]);
    const validPngDataUri = `data:image/png;base64,${Buffer.from(validPng).toString('base64')}`;

    expect(isSafeImagePreviewSource(validPngDataUri, 'png').safe).toBe(true);
    expect(
      isSafeImagePreviewSource(
        'data:image/svg+xml;utf8,<svg xmlns="http://www.w3.org/2000/svg" width="100%" height="100%"><rect/></svg>',
        'svg',
      ).safe,
    ).toBe(true);

    // 核心安全红线：未经实际字节审计的裸 blob: URL 必须一律拦截！
    for (const blobCase of [
      { src: 'blob:null/safe-preview-1', format: 'png' },
      { src: 'blob:https://tauri.localhost/unverified-svg', format: 'svg' },
      { src: 'blob:http://localhost:1420/unverified-img', format: 'webp' },
    ]) {
      const res = isSafeImagePreviewSource(blobCase.src, blobCase.format);
      expect(res.safe, `Unverified blob URL must be blocked: ${blobCase.src}`).toBe(false);
      expect(res.reason).toContain('blob:');
    }

    // 显式拒绝伪造单字节图片、外链、危险协议与跨格式 MIME 伪装
    const blockedSources: Array<{ src: string; format?: string }> = [
      { src: 'data:image/png;base64,AA==', format: 'png' },
      { src: 'http://evil.example/a.png', format: 'png' },
      { src: 'https://evil.example/a.png', format: 'png' },
      { src: '//evil.example/a.png', format: 'png' },
      { src: 'javascript:alert(1)', format: 'png' },
      { src: 'vbscript:msgbox(1)', format: 'png' },
      { src: 'file:///etc/passwd', format: 'png' },
      { src: 'data:text/html,<script>alert(1)</script>', format: 'png' },
      {
        src: `data:image/svg+xml;base64,${Buffer.from('<svg><script>alert(1)</script></svg>', 'utf8').toString('base64')}`,
        format: 'svg',
      },
      {
        src: `data:image/svg+xml;utf8,${encodeURIComponent('<svg onload="alert(1)"><rect/></svg>')}`,
        format: 'svg',
      },
      {
        src: 'data:image/svg+xml;base64,!!!invalid-base64!!!',
        format: 'svg',
      },
      {
        src: 'data:image/svg+xml;utf8,<svg xmlns="http://www.w3.org/2000/svg"><rect/></svg>',
        format: 'png',
      },
    ];

    for (const item of blockedSources) {
      const check = isSafeImagePreviewSource(item.src, item.format);
      expect(check.safe, `Expected source "${item.src}" to be rejected`).toBe(false);
      expect(check.reason).toBeTruthy();
    }

    // auditImagePreviewPayload 拦截非法 UTF-8 / NUL SVG、元数据上下文错配与跨格式 MIME
    const invalidUtf8Svg = auditImagePreviewPayload(
      { bytes: new Uint8Array([0xff, 0xfe, 0x3c, 0x73, 0x76, 0x67]), mimeType: 'image/svg+xml' },
      'svg',
    );
    expect(invalidUtf8Svg.safe).toBe(false);
    expect(invalidUtf8Svg.violations).toContain('invalid_utf8_svg');

    const nulByteSvg = auditImagePreviewPayload(
      { bytes: new Uint8Array([0x3c, 0x73, 0x76, 0x67, 0x00, 0x3e]), mimeType: 'image/svg+xml' },
      'svg',
    );
    expect(nulByteSvg.safe).toBe(false);
    expect(nulByteSvg.violations).toContain('invalid_utf8_svg');

    const ctxMismatch = auditImagePreviewPayload(
      {
        bytes: validPng,
        mimeType: 'image/png',
        metadata: { basis: 'Unstaged', side: 'new' },
      },
      'png',
      { basis: 'Staged', side: 'old' },
    );
    expect(ctxMismatch.safe).toBe(false);
    expect(ctxMismatch.violations).toContain('metadata_context_mismatch');

    // 会话管理器在面对未审计裸 blob: 与恶意 SVG 实际字节时，绝不创建任何 Object URL 并进入 blocked 状态
    const urlTracker = createTrackingObjectUrlFactory();
    const oldHandle = 'preview://repo-10f2/v5-2/old/svg-evil';
    const newHandle = 'preview://repo-10f2/v5-2/new/blob-unverified';
    const evilSvgDiff = makeImageDiffResponse({
      repoPath: 'assets/unsafe.svg',
      displayPath: 'assets/unsafe.svg',
      imageDiff: {
        oldSide: {
          fingerprint: 'sha256:evil-old',
          previewHandle: oldHandle,
          width: 64,
          height: 64,
          byteSize: 64,
          format: 'svg',
        },
        newSide: {
          fingerprint: 'sha256:blob-new',
          previewHandle: newHandle,
          width: 64,
          height: 64,
          byteSize: 64,
          format: 'svg',
        },
      },
    });

    const mgr = createImagePreviewSessionManager({
      resolvePreview: async (ctx) => {
        if (ctx.side === 'old') {
          return {
            bytes: new TextEncoder().encode(
              '<svg xmlns="http://www.w3.org/2000/svg"><style>rect{fill:url(leak.svg#p)}</style><rect/></svg>',
            ),
            mimeType: 'image/svg+xml',
          };
        }
        return null;
      },
      createObjectUrl: urlTracker.createObjectUrl,
      revokeObjectUrl: urlTracker.revokeObjectUrl,
      releasePreview: () => undefined,
    });
    await mgr.sync(evilSvgDiff, {
      [newHandle]: 'blob:null/unverified-svg',
    });

    const blockedState = mgr.getState();
    expect(blockedState.oldSide.status).toBe('blocked');
    expect(blockedState.oldSide.securityViolations).toContain('forbidden_css_external_url');
    expect(blockedState.newSide.status).toBe('blocked');
    expect(blockedState.newSide.securityViolations).toContain('unverified_blob_url');
    expect(urlTracker.createdUrls).toHaveLength(0);
    await mgr.dispose();

    // ImageDiff SSR 对恶意 SVG 字节与裸 blob: URL 展示安全拦截卡片且绝不渲染 <img>
    const rendered = render(ImageDiff, {
      props: {
        diff: evilSvgDiff,
        previewSources: {
          [oldHandle]: {
            bytes: new TextEncoder().encode(
              '<svg onload="alert(1)"><script>alert(2)</script></svg>',
            ),
            mimeType: 'image/svg+xml',
          },
          [newHandle]: 'blob:null/unverified-direct',
        },
      },
    });

    expect(rendered.body).toContain('data-testid="image-diff-security-blocked-old"');
    expect(rendered.body).toContain('data-testid="image-diff-security-blocked-new"');
    expect(rendered.body).not.toContain('data-testid="image-diff-img-old"');
    expect(rendered.body).not.toContain('data-testid="image-diff-img-new"');
  });
});

describe('10F.2 预览句柄生命周期释放、Object URL 回收与 DiffViewer 完整 DiffResponse 迟到释放（P1-03 / a15）', () => {
  it('defaultReleaseImagePreview 在非 Tauri 环境静默忽略，注入 IPC 适配器后精准派发 media.release 动作', async () => {
    await expect(
      defaultReleaseImagePreview('preview://repo-10f2/v1-1/old/1', { repoId: 'repo-10f2' }),
    ).resolves.toBeUndefined();

    const calls: Array<{ command: string; args?: Record<string, unknown> }> = [];
    setIpcTransportAdapter({
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        calls.push({ command, args });
        const empty: unknown = undefined;
        return empty as T;
      },
    });

    await defaultReleaseImagePreview('preview://repo-10f2/v3-2/new/9', { repoId: 'repo-10f2' });
    expect(calls).toEqual([
      {
        command: IPC_COMMANDS.ACTION_DISPATCH,
        args: {
          actionId: 'media.release:preview://repo-10f2/v3-2/new/9',
          repoId: 'repo-10f2',
        },
      },
    ]);
  });

  it('DiffViewer 控制器在快速切文件、切基准、迟到响应拒收、校验失败、替换与卸载路径全量释放双侧 previewHandle 且零重复释放（P1-03）', async () => {
    const released: Array<{ handle: string; repoId?: string }> = [];
    const pendingFetchers = new Map<
      string,
      { resolve: (resp: DiffResponse) => void; reject: (err: unknown) => void }
    >();
    const requestedOrder: DiffRequest[] = [];

    const controller = createDiffViewerController({
      fetcher: (req) =>
        new Promise<DiffResponse>((resolve, reject) => {
          requestedOrder.push(req);
          pendingFetchers.set(`${req.repoPath}|${req.basis}|${req.requestId ?? ''}`, {
            resolve,
            reject,
          });
        }),
      releasePreview: (handle, ctx) => {
        released.push({ handle, repoId: ctx?.repoId });
      },
    });

    // 1. 快速切文件：打开 fileA（挂起），立即切换到 fileB
    const fetchA = controller.setTarget({
      repoId: 'repo-p103',
      repoPath: 'assets/a.png',
      stateVersion: 1,
      indexVersion: 1,
    });
    const reqA = requestedOrder[0];
    expect(reqA).toBeDefined();

    const fetchB = controller.setTarget({
      repoId: 'repo-p103',
      repoPath: 'assets/b.png',
      stateVersion: 1,
      indexVersion: 1,
    });
    const reqB = requestedOrder[1];
    expect(reqB).toBeDefined();

    const respB = makeImageDiffResponse({
      repoId: 'repo-p103',
      repoPath: 'assets/b.png',
      displayPath: 'assets/b.png',
      basis: 'Unstaged',
      stateVersion: 1,
      indexVersion: 1,
      requestId: reqB.requestId ?? null,
      sourceFingerprint: 'sha256:b-unstaged',
      imageDiff: {
        oldSide: {
          fingerprint: 'fp-b-old',
          previewHandle: 'preview://repo-p103/v1-1/old/b',
          width: 8,
          height: 6,
          byteSize: 120,
          format: 'png',
        },
        newSide: {
          fingerprint: 'fp-b-new',
          previewHandle: 'preview://repo-p103/v1-1/new/b',
          width: 12,
          height: 9,
          byteSize: 180,
          format: 'png',
        },
      },
    });
    pendingFetchers.get(`${reqB.repoPath}|${reqB.basis}|${reqB.requestId ?? ''}`)?.resolve(respB);
    await fetchB;
    expect(controller.getState().activeDiff?.repoPath).toBe('assets/b.png');

    // 此时迟到的完整 fileA DiffResponse 到达：必须被拒收并显式释放 fileA 的 old 与 new 双侧句柄
    const lateRespA = makeImageDiffResponse({
      repoId: 'repo-p103',
      repoPath: 'assets/a.png',
      displayPath: 'assets/a.png',
      basis: 'Unstaged',
      stateVersion: 1,
      indexVersion: 1,
      requestId: reqA.requestId ?? null,
      sourceFingerprint: 'sha256:a-unstaged',
      imageDiff: {
        oldSide: {
          fingerprint: 'fp-a-old',
          previewHandle: 'preview://repo-p103/v1-1/old/a-late',
          width: 4,
          height: 3,
          byteSize: 100,
          format: 'png',
        },
        newSide: {
          fingerprint: 'fp-a-new',
          previewHandle: 'preview://repo-p103/v1-1/new/a-late',
          width: 8,
          height: 6,
          byteSize: 150,
          format: 'png',
        },
      },
    });
    pendingFetchers
      .get(`${reqA.repoPath}|${reqA.basis}|${reqA.requestId ?? ''}`)
      ?.resolve(lateRespA);
    await fetchA;
    await flushMicrotasks();

    expect(controller.getState().activeDiff?.repoPath).toBe('assets/b.png');
    expect(controller.getState().droppedStaleCount).toBe(1);
    expect(released.map((r) => r.handle)).toContain('preview://repo-p103/v1-1/old/a-late');
    expect(released.map((r) => r.handle)).toContain('preview://repo-p103/v1-1/new/a-late');

    // 2. 切换基准（Unstaged -> Staged）：未移交的 b-unstaged 双侧句柄立即释放，随后快速再切回使迟到 Staged 释放
    const fetchBStaged = controller.setBasis('Staged');
    const reqBStaged = requestedOrder[2];
    expect(released.map((r) => r.handle)).toContain('preview://repo-p103/v1-1/old/b');
    expect(released.map((r) => r.handle)).toContain('preview://repo-p103/v1-1/new/b');

    const fetchC = controller.setTarget({
      repoId: 'repo-p103',
      repoPath: 'assets/c.png',
      stateVersion: 2,
      indexVersion: 2,
    });
    const reqC = requestedOrder[3];

    // 迟到的 b-Staged 完整响应到达 -> 双侧句柄全部释放
    pendingFetchers
      .get(`${reqBStaged.repoPath}|${reqBStaged.basis}|${reqBStaged.requestId ?? ''}`)
      ?.resolve(
        makeImageDiffResponse({
          repoId: 'repo-p103',
          repoPath: 'assets/b.png',
          basis: 'Staged',
          stateVersion: 1,
          indexVersion: 1,
          requestId: reqBStaged.requestId ?? null,
          imageDiff: {
            oldSide: {
              fingerprint: 'fp-bs-old',
              previewHandle: 'preview://repo-p103/v1-1/old/b-staged-late',
              width: 4,
              height: 3,
              byteSize: 90,
              format: 'png',
            },
            newSide: {
              fingerprint: 'fp-bs-new',
              previewHandle: 'preview://repo-p103/v1-1/new/b-staged-late',
              width: 8,
              height: 6,
              byteSize: 110,
              format: 'png',
            },
          },
        }),
      );
    await fetchBStaged;
    await flushMicrotasks();

    expect(released.map((r) => r.handle)).toContain('preview://repo-p103/v1-1/old/b-staged-late');
    expect(released.map((r) => r.handle)).toContain('preview://repo-p103/v1-1/new/b-staged-late');

    // 3. 校验失败路径（applyExternalResponse 错版本）同样释放双侧句柄
    const respC = makeImageDiffResponse({
      repoId: 'repo-p103',
      repoPath: 'assets/c.png',
      basis: 'Staged',
      stateVersion: 2,
      indexVersion: 2,
      requestId: reqC.requestId ?? null,
      imageDiff: {
        oldSide: {
          fingerprint: 'fp-c-old',
          previewHandle: 'preview://repo-p103/v2-2/old/c',
          width: 4,
          height: 3,
          byteSize: 100,
          format: 'png',
        },
        newSide: {
          fingerprint: 'fp-c-new',
          previewHandle: 'preview://repo-p103/v2-2/new/c',
          width: 8,
          height: 6,
          byteSize: 120,
          format: 'png',
        },
      },
    });
    pendingFetchers.get(`${reqC.repoPath}|${reqC.basis}|${reqC.requestId ?? ''}`)?.resolve(respC);
    await fetchC;

    const badExternal = controller.applyExternalResponse(
      makeImageDiffResponse({
        repoId: 'repo-p103',
        repoPath: 'assets/c.png',
        basis: 'Staged',
        stateVersion: 1,
        indexVersion: 1,
        requestId: 'stale-ext-req',
        imageDiff: {
          oldSide: {
            fingerprint: 'fp-ext-old',
            previewHandle: 'preview://repo-p103/v1-1/old/ext-rejected',
            width: 4,
            height: 3,
            byteSize: 80,
            format: 'png',
          },
          newSide: {
            fingerprint: 'fp-ext-new',
            previewHandle: 'preview://repo-p103/v1-1/new/ext-rejected',
            width: 8,
            height: 6,
            byteSize: 90,
            format: 'png',
          },
        },
      }),
    );
    await flushMicrotasks();
    expect(badExternal.valid).toBe(false);
    expect(released.map((r) => r.handle)).toContain('preview://repo-p103/v1-1/old/ext-rejected');
    expect(released.map((r) => r.handle)).toContain('preview://repo-p103/v1-1/new/ext-rejected');

    // 4. 卸载 dispose 释放当前未移交句柄，并保证全过程零重复释放
    expect(extractDiffPreviewHandles(respC)).toEqual([
      'preview://repo-p103/v2-2/old/c',
      'preview://repo-p103/v2-2/new/c',
    ]);
    controller.dispose();
    await flushMicrotasks();
    expect(released.map((r) => r.handle)).toContain('preview://repo-p103/v2-2/old/c');
    expect(released.map((r) => r.handle)).toContain('preview://repo-p103/v2-2/new/c');

    // 验证已移交的句柄由外部 ImageDiff 独占释放，dispose 不会二次释放
    const handedReleased: string[] = [];
    const handedCtrl = createDiffViewerController({
      fetcher: async (req) =>
        makeImageDiffResponse({
          repoId: req.repoId,
          repoPath: req.repoPath,
          basis: req.basis,
          stateVersion: req.stateVersion,
          indexVersion: req.indexVersion,
          requestId: req.requestId ?? null,
          imageDiff: {
            oldSide: {
              fingerprint: 'fp-h-old',
              previewHandle: 'preview://handed/old',
              width: 4,
              height: 3,
              byteSize: 100,
              format: 'png',
            },
            newSide: null,
          },
        }),
      releasePreview: (h) => {
        handedReleased.push(h);
      },
    });
    const handedResp = await handedCtrl.setTarget({
      repoId: 'repo-handed',
      repoPath: 'assets/h.png',
      stateVersion: 1,
      indexVersion: 1,
    });
    handedCtrl.markPreviewHandlesHandedOff(handedResp!);
    handedCtrl.dispose();
    await flushMicrotasks();
    expect(handedReleased).toEqual([]);

    const uniqueHandles = new Set(released.map((r) => r.handle));
    expect(uniqueHandles.size).toBe(released.length);
  });

  it('切换文件、切换基准、版本升版与卸载均释放旧句柄并 revokeObjectURL，同时拒收迟到字节且不浪费 Object URL', async () => {
    const released: Array<{ handle: string; repoId?: string }> = [];
    const urlTracker = createTrackingObjectUrlFactory();
    const pendingResolvers = new Map<
      string,
      {
        resolve: (val: ResolvePreviewResult | null) => void;
        reject: (err: unknown) => void;
      }
    >();

    const pngA1 = makeValidPng(4, 3, [0x10, 0x20, 0x30, 0xff]);
    const pngA2 = makeValidPng(6, 4, [0x40, 0x50, 0x60, 0xff]);
    const pngB1 = makeValidPng(8, 6, [0x70, 0x80, 0x90, 0xff]);
    const pngB2 = makeValidPng(10, 8, [0xa0, 0xb0, 0xc0, 0xff]);

    const manager = createImagePreviewSessionManager({
      resolvePreview: (ctx) =>
        new Promise<ResolvePreviewResult | null>((resolve, reject) => {
          pendingResolvers.set(ctx.previewHandle, { resolve, reject });
        }),
      releasePreview: (handle, ctx) => {
        released.push({ handle, repoId: ctx?.repoId });
      },
      createObjectUrl: urlTracker.createObjectUrl,
      revokeObjectUrl: urlTracker.revokeObjectUrl,
    });

    // 1. 打开文件 A
    const diffA = makeImageDiffResponse({
      repoId: 'repo-life',
      repoPath: 'assets/a.png',
      basis: 'Unstaged',
      stateVersion: 1,
      indexVersion: 1,
      sourceFingerprint: 'sha256:a-v1',
      imageDiff: {
        oldSide: {
          fingerprint: 'fp-a-old',
          previewHandle: 'preview://repo-life/v1-1/old/a',
          width: 4,
          height: 3,
          byteSize: pngA1.byteLength,
          format: 'png',
        },
        newSide: {
          fingerprint: 'fp-a-new',
          previewHandle: 'preview://repo-life/v1-1/new/a',
          width: 6,
          height: 4,
          byteSize: pngA2.byteLength,
          format: 'png',
        },
      },
    });

    const syncA = manager.sync(diffA);
    expect(manager.getState().oldSide.status).toBe('loading');
    expect(manager.getState().newSide.status).toBe('loading');

    pendingResolvers.get('preview://repo-life/v1-1/old/a')?.resolve({
      bytes: pngA1,
      mimeType: 'image/png',
    });
    pendingResolvers.get('preview://repo-life/v1-1/new/a')?.resolve({
      bytes: pngA2,
      mimeType: 'image/png',
    });
    await syncA;

    const aOldUrl = manager.getState().oldSide.src!;
    const aNewUrl = manager.getState().newSide.src!;
    expect(aOldUrl.startsWith('blob:')).toBe(true);
    expect(aNewUrl.startsWith('blob:')).toBe(true);

    // 2. 切换至文件 B：A 双侧句柄与 Object URL 立即释放回收
    const diffB = makeImageDiffResponse({
      repoId: 'repo-life',
      repoPath: 'assets/b.png',
      basis: 'Unstaged',
      stateVersion: 1,
      indexVersion: 1,
      sourceFingerprint: 'sha256:b-v1',
      imageDiff: {
        oldSide: {
          fingerprint: 'fp-b-old',
          previewHandle: 'preview://repo-life/v1-1/old/b',
          width: 8,
          height: 6,
          byteSize: pngB1.byteLength,
          format: 'png',
        },
        newSide: {
          fingerprint: 'fp-b-new',
          previewHandle: 'preview://repo-life/v1-1/new/b',
          width: 10,
          height: 8,
          byteSize: pngB2.byteLength,
          format: 'png',
        },
      },
    });

    const syncB = manager.sync(diffB);
    expect(released.map((r) => r.handle)).toEqual([
      'preview://repo-life/v1-1/old/a',
      'preview://repo-life/v1-1/new/a',
    ]);
    expect(urlTracker.revokedUrls).toEqual([aOldUrl, aNewUrl]);

    // 3. 在 B 尚未返回前立即切换基准至 Staged
    const diffBStaged = makeImageDiffResponse({
      repoId: 'repo-life',
      repoPath: 'assets/b.png',
      basis: 'Staged',
      stateVersion: 1,
      indexVersion: 1,
      sourceFingerprint: 'sha256:b-staged-v1',
      imageDiff: {
        oldSide: {
          fingerprint: 'fp-b-staged-old',
          previewHandle: 'preview://repo-life/v1-1/old/b-staged',
          width: 4,
          height: 3,
          byteSize: pngA1.byteLength,
          format: 'png',
        },
        newSide: {
          fingerprint: 'fp-b-staged-new',
          previewHandle: 'preview://repo-life/v1-1/new/b-staged',
          width: 8,
          height: 6,
          byteSize: pngB1.byteLength,
          format: 'png',
        },
      },
    });

    const syncBStaged = manager.sync(diffBStaged);
    pendingResolvers.get('preview://repo-life/v1-1/old/b-staged')?.resolve({
      bytes: pngA1,
      mimeType: 'image/png',
    });
    pendingResolvers.get('preview://repo-life/v1-1/new/b-staged')?.resolve({
      bytes: pngB1,
      mimeType: 'image/png',
    });
    await syncBStaged;

    const bStagedOldUrl = manager.getState().oldSide.src!;
    const bStagedNewUrl = manager.getState().newSide.src!;
    const urlsBeforeLateB = urlTracker.createdUrls.length;

    // 迟到的 B-Unstaged 字节响应与异常到达：必须被拒收且不为迟到响应创建多余 Object URL
    pendingResolvers.get('preview://repo-life/v1-1/old/b')?.resolve({
      bytes: pngB1,
      mimeType: 'image/png',
    });
    pendingResolvers.get('preview://repo-life/v1-1/new/b')?.reject(new Error('late network fail'));
    await syncB;

    expect(manager.getState().oldSide.src).toBe(bStagedOldUrl);
    expect(manager.getState().newSide.src).toBe(bStagedNewUrl);
    expect(manager.getState().newSide.status).toBe('ready');
    expect(manager.getState().droppedStaleCount).toBe(2);
    expect(manager.getState().lastDroppedReason).toBe('basis_mismatch');
    expect(urlTracker.createdUrls.length).toBe(urlsBeforeLateB);

    // 4. 版本升版并卸载：释放全部旧句柄与 Object URL，无重复释放
    const diffBV2 = makeImageDiffResponse({
      repoId: 'repo-life',
      repoPath: 'assets/b.png',
      basis: 'Staged',
      stateVersion: 2,
      indexVersion: 2,
      sourceFingerprint: 'sha256:b-staged-v2',
      imageDiff: {
        oldSide: {
          fingerprint: 'fp-b-v2-old',
          previewHandle: 'preview://repo-life/v2-2/old/b-v2',
          width: 4,
          height: 3,
          byteSize: pngA1.byteLength,
          format: 'png',
        },
        newSide: {
          fingerprint: 'fp-b-v2-new',
          previewHandle: 'preview://repo-life/v2-2/new/b-v2',
          width: 10,
          height: 8,
          byteSize: pngB2.byteLength,
          format: 'png',
        },
      },
    });

    const syncBV2 = manager.sync(diffBV2);
    expect(urlTracker.revokedUrls).toContain(bStagedOldUrl);
    expect(urlTracker.revokedUrls).toContain(bStagedNewUrl);

    await manager.dispose();
    expect(manager.getState().disposed).toBe(true);
    expect(manager.getState().activeHandles).toEqual([]);
    expect(released.map((r) => r.handle)).toContain('preview://repo-life/v2-2/old/b-v2');
    expect(released.map((r) => r.handle)).toContain('preview://repo-life/v2-2/new/b-v2');

    pendingResolvers.get('preview://repo-life/v2-2/old/b-v2')?.resolve({
      bytes: pngA1,
      mimeType: 'image/png',
    });
    pendingResolvers.get('preview://repo-life/v2-2/new/b-v2')?.resolve({
      bytes: pngB2,
      mimeType: 'image/png',
    });
    await syncBV2;

    expect(manager.getState().lastDroppedReason).toBe('disposed');
    const uniqueReleased = new Set(released.map((r) => r.handle));
    expect(uniqueReleased.size).toBe(released.length);
  });

  it('精确区分 repoId / stateVersion / indexVersion / fingerprint 迟到失配维度，并支持运行时 img onerror 降级', async () => {
    const urlTracker = createTrackingObjectUrlFactory();
    const deferred = new Map<string, (val: ResolvePreviewResult | null) => void>();
    const validPng = makeValidPng(4, 3, [0x22, 0x44, 0x66, 0xff]);

    const manager = createImagePreviewSessionManager({
      resolvePreview: (ctx) =>
        new Promise<ResolvePreviewResult | null>((resolve) => {
          deferred.set(ctx.previewHandle, resolve);
        }),
      releasePreview: () => undefined,
      createObjectUrl: urlTracker.createObjectUrl,
      revokeObjectUrl: urlTracker.revokeObjectUrl,
    });

    const base = makeImageDiffResponse({
      repoId: 'repo-1',
      repoPath: 'assets/x.png',
      stateVersion: 10,
      indexVersion: 4,
      imageDiff: {
        oldSide: {
          fingerprint: 'fp-1',
          previewHandle: 'preview://h-state-old',
          width: 4,
          height: 3,
          byteSize: validPng.byteLength,
          format: 'png',
        },
        newSide: null,
      },
    });

    const pState = manager.sync(base);
    const pStateV11 = manager.sync({
      ...base,
      stateVersion: 11,
      sourceFingerprint: 'sha256:s11',
      imageDiff: {
        oldSide: {
          fingerprint: 'fp-1',
          previewHandle: 'preview://h-state-v11',
          width: 4,
          height: 3,
          byteSize: validPng.byteLength,
          format: 'png',
        },
        newSide: null,
      },
    });
    deferred.get('preview://h-state-old')?.({ bytes: validPng, mimeType: 'image/png' });
    await pState;
    expect(manager.getState().lastDroppedReason).toBe('stale_state_version');

    const pIndexV5 = manager.sync({
      ...base,
      stateVersion: 11,
      indexVersion: 5,
      sourceFingerprint: 'sha256:i5',
      imageDiff: {
        oldSide: {
          fingerprint: 'fp-1',
          previewHandle: 'preview://h-index-v5',
          width: 4,
          height: 3,
          byteSize: validPng.byteLength,
          format: 'png',
        },
        newSide: null,
      },
    });
    deferred.get('preview://h-state-v11')?.({ bytes: validPng, mimeType: 'image/png' });
    await pStateV11;
    expect(manager.getState().lastDroppedReason).toBe('stale_index_version');

    const pFp = manager.sync({
      ...base,
      stateVersion: 11,
      indexVersion: 5,
      sourceFingerprint: 'sha256:fp2',
      imageDiff: {
        oldSide: {
          fingerprint: 'fp-2',
          previewHandle: 'preview://h-fp-2',
          width: 4,
          height: 3,
          byteSize: validPng.byteLength,
          format: 'png',
        },
        newSide: null,
      },
    });
    deferred.get('preview://h-index-v5')?.({ bytes: validPng, mimeType: 'image/png' });
    await pIndexV5;
    expect(manager.getState().lastDroppedReason).toBe('fingerprint_mismatch');

    const pRepo2 = manager.sync({
      ...base,
      repoId: 'repo-2',
      stateVersion: 11,
      indexVersion: 5,
      sourceFingerprint: 'sha256:r2',
      imageDiff: {
        oldSide: {
          fingerprint: 'fp-r2',
          previewHandle: 'preview://h-repo-2',
          width: 4,
          height: 3,
          byteSize: validPng.byteLength,
          format: 'png',
        },
        newSide: null,
      },
    });
    deferred.get('preview://h-fp-2')?.({ bytes: validPng, mimeType: 'image/png' });
    await pFp;
    expect(manager.getState().lastDroppedReason).toBe('repo_mismatch');

    deferred.get('preview://h-repo-2')?.({ bytes: validPng, mimeType: 'image/png' });
    await pRepo2;
    expect(manager.getState().oldSide.status).toBe('ready');
    const liveUrl = manager.getState().oldSide.src!;

    manager.markImageLoadError('old', 'preview://h-fp-2', 'stale error');
    expect(manager.getState().oldSide.status).toBe('ready');

    manager.markImageLoadError('old', 'preview://h-repo-2', 'decode failed');
    expect(manager.getState().oldSide.status).toBe('error');
    expect(manager.getState().oldSide.errorMessage).toBe('decode failed');
    expect(urlTracker.revokedUrls).toContain(liveUrl);

    await manager.dispose();
  });

  it('客户端真实挂载 ImageDiff.svelte 时通过 resolvePreview 字节审计创建 Blob URL，切换与卸载自动释放句柄', async () => {
    const host = createInMemorySvelteRenderer();
    const ClientImageDiff = await compileClientImageDiffForMount(host.renderer);

    const pngOld = makeValidPng(4, 3, [0x20, 0x60, 0xd0, 0xff]);
    const pngNew = makeValidPng(8, 6, [0x16, 0xa3, 0x4a, 0xff]);
    const pngSecond = makeValidPng(10, 8, [0xea, 0x58, 0x0c, 0xff]);

    const released: string[] = [];
    const diffStore = writable<DiffResponse>(
      makeImageDiffResponse({
        repoId: 'repo-mount',
        repoPath: 'assets/first.png',
        sourceFingerprint: 'sha256:first',
        imageDiff: {
          oldSide: {
            fingerprint: 'fp-m1-old',
            previewHandle: 'preview://repo-mount/v1-1/old/1',
            width: 4,
            height: 3,
            byteSize: pngOld.byteLength,
            format: 'png',
          },
          newSide: {
            fingerprint: 'fp-m1-new',
            previewHandle: 'preview://repo-mount/v1-1/new/2',
            width: 8,
            height: 6,
            byteSize: pngNew.byteLength,
            format: 'png',
          },
        },
      }),
    );
    const diffSignal = fromStore(diffStore);

    const root = host.createHostRoot();
    const mounted = mount(ClientImageDiff, {
      target: root,
      renderer: host.renderer,
      props: {
        get diff() {
          return diffSignal.current;
        },
        resolvePreview: async (ctx) => ({
          bytes:
            ctx.previewHandle === 'preview://repo-mount/v2-2/old/3'
              ? pngSecond
              : ctx.side === 'old'
                ? pngOld
                : pngNew,
          mimeType: 'image/png',
        }),
        releasePreview: (handle) => {
          released.push(handle);
        },
      },
    });
    flushSync();
    await flushMicrotasks();
    flushSync();

    const oldImg = host.findByTestId(root, 'image-diff-img-old');
    const newImg = host.findByTestId(root, 'image-diff-img-new');
    expect(oldImg).not.toBeNull();
    expect(newImg).not.toBeNull();
    expect(oldImg?.attributes.get('src')?.startsWith('blob:')).toBe(true);
    expect(newImg?.attributes.get('src')?.startsWith('blob:')).toBe(true);

    // 触发旧图运行时 onerror -> 切换为受控错误态
    host.dispatchEvent(oldImg!, 'error');
    expect(host.findByTestId(root, 'image-diff-side-error-old')).not.toBeNull();
    expect(host.findByTestId(root, 'image-diff-img-old')).toBeNull();

    // 切换到新文件 -> 自动释放上一组两个句柄
    diffSignal.current = makeImageDiffResponse({
      repoId: 'repo-mount',
      repoPath: 'assets/second.png',
      stateVersion: 2,
      indexVersion: 2,
      sourceFingerprint: 'sha256:second',
      imageDiff: {
        oldSide: {
          fingerprint: 'fp-m2-old',
          previewHandle: 'preview://repo-mount/v2-2/old/3',
          width: 10,
          height: 8,
          byteSize: pngSecond.byteLength,
          format: 'png',
        },
        newSide: null,
      },
    });
    flushSync();
    await flushMicrotasks();
    flushSync();

    expect(released).toContain('preview://repo-mount/v1-1/old/1');
    expect(released).toContain('preview://repo-mount/v1-1/new/2');
    expect(host.findByTestId(root, 'image-diff-missing-new')).not.toBeNull();

    // 卸载组件 -> 自动释放当前活跃句柄
    await unmount(mounted);
    await flushMicrotasks();
    expect(released).toContain('preview://repo-mount/v2-2/old/3');
  });
});

describe('10F.2 元数据变更卡片（ModeOnly / RenameOnly / 复合纯元数据改名+chmod）与窄栏滚动（P1-07 / P2-02 / a16）', () => {
  it('formatGitModeLabel 精准映射常见 Git 权限模式及 null', () => {
    expect(formatGitModeLabel('100644')).toBe('100644（普通文件）');
    expect(formatGitModeLabel('100755')).toBe('100755（可执行文件）');
    expect(formatGitModeLabel('120000')).toBe('120000（符号链接）');
    expect(formatGitModeLabel('160000')).toBe('160000（Git 子模块）');
    expect(formatGitModeLabel(null)).toBe('无');
    expect(formatGitModeLabel('100600')).toBe('100600');
  });

  it('纯 Mode 变更（100644 ↔ 100755）渲染 MetadataDiff 卡片且无伪文本 Hunk 或笼统二进制提示', () => {
    const modeDiff = makeMetadataDiffResponse({
      kind: 'ModeOnly',
      basis: 'Staged',
      oldMode: '100644',
      newMode: '100755',
      repoPath: 'bin/turret-helper.sh',
      displayPath: 'bin/turret-helper.sh',
      oldPath: 'bin/turret-helper.sh',
      newPath: 'bin/turret-helper.sh',
    });

    const desc = describeMetadataChange(modeDiff);
    expect(desc.kind).toBe('ModeOnly');
    expect(desc.hasModeChange).toBe(true);
    expect(desc.hasPathChange).toBe(false);
    expect(desc.isCompoundMetadata).toBe(false);
    expect(desc.hasContentChange).toBe(false);
    expect(desc.contentIdentical).toBe(true);
    expect(desc.modeChangeText).toBe('100644（普通文件） → 100755（可执行文件）');

    const rendered = render(MetadataDiff, { props: { diff: modeDiff } });
    const rootTag = extractTagByTestId(rendered.body, 'metadata-diff-card');
    expect(rootTag).toContain('data-metadata-kind="ModeOnly"');
    expect(rootTag).toContain('data-metadata-compound="false"');
    expect(rootTag).toContain('data-basis="Staged"');
    expect(rendered.body).toContain('100644（普通文件）');
    expect(rendered.body).toContain('100755（可执行文件）');
    expect(rendered.body).toContain('仅文件权限变更，无文本内容差异');
    expect(rendered.body).not.toContain('data-testid="diff-hunk-header"');
    expect(rendered.body).not.toContain('data-testid="diff-line-row"');
    expect(rendered.body).not.toContain('二进制内容');

    const reverseModeDiff = makeMetadataDiffResponse({
      kind: 'ModeOnly',
      basis: 'Unstaged',
      oldMode: '100755',
      newMode: '100644',
    });
    const reverseDesc = describeMetadataChange(reverseModeDiff);
    expect(reverseDesc.modeChangeText).toBe('100755（可执行文件） → 100644（普通文件）');
    const reverseRendered = render(MetadataDiff, { props: { diff: reverseModeDiff } });
    expect(extractTagByTestId(reverseRendered.body, 'metadata-diff-card')).toContain(
      'data-basis="Unstaged"',
    );
  });

  it('同 blob 同时改名与 chmod 复合纯元数据展示路径与权限双维度、无伪 Patch、且在窄栏长路径下可纵向滚动与复制（P1-07 / P2-02）', () => {
    const longOldPath =
      'packages/services/deployment/pipelines/legacy/very-deeply-nested-directory/run-release-old.sh';
    const longNewPath =
      'packages/services/deployment/pipelines/modern/very-deeply-nested-directory/run-release-v2.sh';

    const compoundVariants: DiffResponse[] = [
      makeMetadataDiffResponse({
        kind: 'RenameOnly',
        basis: 'Staged',
        repoPath: longNewPath,
        displayPath: longNewPath,
        oldPath: longOldPath,
        newPath: longNewPath,
        oldMode: '100644',
        newMode: '100755',
      }),
      makeMetadataDiffResponse({
        kind: 'ModeOnly',
        basis: 'Unstaged',
        repoPath: longNewPath,
        displayPath: longNewPath,
        oldPath: longOldPath,
        newPath: longNewPath,
        oldMode: '100644',
        newMode: '100755',
      }),
      // 防御性零文本兜底（即使后端以空 Text 下发，仍不得误入空文本分支）
      makeMetadataDiffResponse({
        kind: 'Text',
        basis: 'Staged',
        repoPath: longNewPath,
        displayPath: longNewPath,
        oldPath: longOldPath,
        newPath: longNewPath,
        oldMode: '100644',
        newMode: '100755',
        lines: [],
        hunkCount: 0,
        contentText: null,
      }),
    ];

    for (const compoundDiff of compoundVariants) {
      expect(metadataIsPureMetadataDiff(compoundDiff)).toBe(true);
      expect(metadataIsCompoundPureMetadataDiff(compoundDiff)).toBe(true);
      expect(diffViewerIsPureMetadataDiff(compoundDiff)).toBe(true);
      expect(diffViewerIsCompoundPureMetadataDiff(compoundDiff)).toBe(true);

      const desc = describeMetadataChange(compoundDiff);
      expect(desc.isCompoundMetadata).toBe(true);
      expect(desc.hasPathChange).toBe(true);
      expect(desc.hasModeChange).toBe(true);
      expect(desc.hasContentChange).toBe(false);
      expect(desc.contentIdentical).toBe(true);
      expect(desc.pathChangeText).toBe(`${longOldPath} → ${longNewPath}`);
      expect(desc.modeChangeText).toBe('100644（普通文件） → 100755（可执行文件）');

      const headerMeta = buildDiffHeaderMeta(compoundDiff);
      expect(headerMeta.kindLabel).toBe('重命名 · 权限变更');
      expect(headerMeta.hasRename).toBe(true);
      expect(headerMeta.hasModeChange).toBe(true);

      const rendered = render(MetadataDiff, { props: { diff: compoundDiff } });
      expect(rendered.body).toContain('data-testid="metadata-diff-scroll"');
      const cardTag = extractTagByTestId(rendered.body, 'metadata-diff-card');
      expect(cardTag).toContain('data-metadata-compound="true"');
      expect(rendered.body).toContain(longOldPath);
      expect(rendered.body).toContain(longNewPath);
      expect(rendered.body).toContain('100644（普通文件）');
      expect(rendered.body).toContain('100755（可执行文件）');
      expect(rendered.body).toContain('data-testid="metadata-diff-copy-old-path"');
      expect(rendered.body).toContain('data-testid="metadata-diff-copy-new-path"');
      expect(rendered.body).not.toContain('data-testid="diff-hunk-header"');
      expect(rendered.body).not.toContain('data-testid="diff-line-row"');
    }

    // DiffViewer 路由复合纯元数据绝不误入空文本或二进制分支
    const viewerHtml = render(DiffViewer, {
      props: {
        diff: compoundVariants[0],
        target: {
          repoId: 'repo-10f2',
          repoPath: longNewPath,
          stateVersion: 3,
          indexVersion: 2,
        },
        basis: 'Staged',
      },
    }).body;
    expect(viewerHtml).toContain('重命名 · 权限变更');
    expect(viewerHtml).toContain(longOldPath);
    expect(viewerHtml).toContain(longNewPath);
    expect(viewerHtml).not.toContain('data-testid="diff-hunk-header"');
    expect(viewerHtml).not.toContain('二进制内容');
  });

  it('混合改动：重命名+改内容与图片+改权限/重命名均完整保留内容与元数据且无伪 Patch', () => {
    const mixedTextDiff = makeMetadataDiffResponse({
      kind: 'Text',
      basis: 'Staged',
      repoPath: 'src/renamed.ts',
      displayPath: 'src/renamed.ts',
      oldPath: 'src/original.ts',
      newPath: 'src/renamed.ts',
      oldMode: '100644',
      newMode: '100755',
      hunkCount: 1,
      lines: [
        {
          kind: 'Addition',
          hunkId: 'hunk-0',
          oldLineNumber: null,
          newLineNumber: 1,
          content: 'export const updated = true;',
        },
      ],
    });
    expect(metadataIsPureMetadataDiff(mixedTextDiff)).toBe(false);
    expect(metadataIsCompoundPureMetadataDiff(mixedTextDiff)).toBe(false);
    const mixedDesc = describeMetadataChange(mixedTextDiff);
    expect(mixedDesc.hasContentChange).toBe(true);
    expect(mixedDesc.contentIdentical).toBe(false);
    expect(mixedDesc.hasPathChange).toBe(true);
    expect(mixedDesc.hasModeChange).toBe(true);

    const pngOld = makeValidPng(6, 4, [0x20, 0x60, 0xd0, 0xff]);
    const pngNew = makeValidPng(10, 8, [0x16, 0xa3, 0x4a, 0xff]);
    const oldHandle = 'preview://repo-10f2/v8-3/old/mixed-img';
    const newHandle = 'preview://repo-10f2/v8-3/new/mixed-img';
    const mixedImageDiff = makeImageDiffResponse({
      repoPath: 'assets/logo-v2.png',
      displayPath: 'assets/logo-v2.png',
      oldPath: 'assets/logo-v1.png',
      newPath: 'assets/logo-v2.png',
      oldMode: '100644',
      newMode: '100755',
      imageDiff: {
        oldSide: {
          fingerprint: 'sha256:mixed-old',
          previewHandle: oldHandle,
          width: 6,
          height: 4,
          byteSize: pngOld.byteLength,
          format: 'png',
        },
        newSide: {
          fingerprint: 'sha256:mixed-new',
          previewHandle: newHandle,
          width: 10,
          height: 8,
          byteSize: pngNew.byteLength,
          format: 'png',
        },
      },
    });

    const rendered = render(ImageDiff, {
      props: {
        diff: mixedImageDiff,
        previewSources: {
          [oldHandle]: { bytes: pngOld, mimeType: 'image/png' },
          [newHandle]: { bytes: pngNew, mimeType: 'image/png' },
        },
      },
    });

    expect(rendered.body).toContain('data-testid="image-diff-meta-rename"');
    expect(rendered.body).toContain('assets/logo-v1.png → assets/logo-v2.png');
    expect(rendered.body).toContain('data-testid="image-diff-meta-mode"');
    expect(rendered.body).toContain('100644（普通文件） → 100755（可执行文件）');
    expect(rendered.body).toContain('data-testid="image-diff-img-old"');
    expect(rendered.body).toContain('data-testid="image-diff-img-new"');
    expect(rendered.body).not.toContain('data-testid="diff-hunk-header"');
    expect(rendered.body).not.toContain('data-testid="diff-line-row"');
  });
});

describe('10F.2 源码安全、零硬编码样式与工程红线静态核验', () => {
  it('ImageDiff.svelte 与 MetadataDiff.svelte 严格遵守安全模板、零硬编码样式、零禁用断言与零越层导入', () => {
    const files = [
      'src/components/diff-viewer/ImageDiff.svelte',
      'src/components/diff-viewer/MetadataDiff.svelte',
    ];

    for (const relPath of files) {
      const source = fs.readFileSync(path.join(REPO_ROOT, relPath), 'utf8');

      expect(source).not.toMatch(/\{@html\b/);
      expect(source).not.toMatch(/<object\b/i);
      expect(source).not.toMatch(/<iframe\b/i);
      expect(source).not.toMatch(/<embed\b/i);

      expect(source).not.toMatch(/@tauri-apps\/api/);
      expect(source).not.toMatch(/\bconsole\.(?:log|debug)\s*\(/);
      expect(source).not.toMatch(/@ts-(?:ignore|nocheck)\b/);
      expect(source).not.toMatch(new RegExp('\\bas\\s+unknown\\s+as\\b'));
      expect(source).not.toMatch(/:\s*any\b|\bas\s+any\b/);

      const styleMatch = /<style[^>]*>([\s\S]*?)<\/style>/.exec(source);
      expect(styleMatch, `Expected <style> block in ${relPath}`).not.toBeNull();
      const styleContent = styleMatch?.[1] ?? '';
      expect(styleContent).not.toMatch(/\d+(?:\.\d+)?px\b/i);
      expect(styleContent).not.toMatch(/\d+(?:\.\d+)?r?em\b/i);
      expect(styleContent).not.toMatch(/#[0-9a-fA-F]{3,8}\b/);
      expect(styleContent).not.toMatch(/\brgba?\s*\(/i);
    }
  });
});
