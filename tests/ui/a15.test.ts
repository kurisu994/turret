// a15: 六类真实可解码图片三版本双基准对比、33 字节截断 PNG 真解码拒绝、img.decode() 与自然尺寸校验、SVG 安全拦截与 media.release 释放（10F P0-10）

import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { pathToFileURL } from 'node:url';
import { render } from 'svelte/server';
import type * as SvelteStoreNamespace from 'svelte/store';
import { afterEach, describe, expect, it, vi } from 'vitest';
import {
  IPC_COMMANDS,
  setIpcTransportAdapter,
  type DiffBasis,
  type DiffResponse,
  type ImageDiffMetadata,
} from '$lib/ipc';
import * as AppModule from '../../src/App.svelte';
import ImageDiff from '../../src/components/diff-viewer/ImageDiff.svelte';
import * as ImageDiffModule from '../../src/components/diff-viewer/ImageDiff.svelte';
import {
  REPO_ROOT,
  TRUNCATED_VP8_WEBP_32_HEX,
  assertImageBasisBytesAndLeaseIntegrity,
  buildRealSixFormatSamples,
  bytesEqual,
  compileClientSvelteComponent,
  createInMemorySvelteRenderer,
  decodeImageDimensionsFromBytes,
  flushMicrotasks,
  makeCorruptedBmpIco,
  makeCorruptedGifValidHeaderAndTrailer,
  makeCorruptedJpegValidHeadersAndEoi,
  makeCorruptedPngInvalidScanlineFilter,
  makeCorruptedPngValidHeaderAndIend,
  makeCorruptedWebpValidHeaderAndPayload,
  makeEmptyShellPngNoIdat,
  makeImageDiffResponse,
  makeTruncatedPngHeaderOnly,
  makeTruncatedVp8Webp32,
  makeValidBmpIco,
  makeValidPng,
  mount,
  readModuleExport,
  resolveRequiredImageDecoderBinary,
  unmount,
  type ImageDeltaSummary,
  type ImagePreviewRequestContext,
  type ImagePreviewSessionManager,
  type ResolvePreviewResult,
  type SvgSecurityValidationResult,
  type TestElementNode,
} from './a-shared';

const svelteStoreClientUrl = pathToFileURL(
  path.resolve(REPO_ROOT, 'node_modules/svelte/src/store/index-client.js'),
).href;
const { fromStore, writable }: typeof SvelteStoreNamespace = await import(svelteStoreClientUrl);

const createProductionImagePreviewResolver = readModuleExport<
  (options?: {
    platform?: 'macos' | 'windows' | 'linux';
    fetchImpl?: typeof fetch;
  }) => (ctx: ImagePreviewRequestContext) => Promise<ResolvePreviewResult | null>
>(AppModule, 'createProductionImagePreviewResolver');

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

function inferFormatFromMime(mime: string): string {
  const lower = mime.toLowerCase();
  if (lower.includes('png')) {
    return 'png';
  }
  if (lower.includes('jpeg') || lower.includes('jpg')) {
    return 'jpg';
  }
  if (lower.includes('gif')) {
    return 'gif';
  }
  if (lower.includes('webp')) {
    return 'webp';
  }
  if (lower.includes('icon')) {
    return 'ico';
  }
  if (lower.includes('svg')) {
    return 'svg';
  }
  return 'unknown';
}

interface ObservedImgDecodeAttempt {
  imgEl: TestElementNode;
  testId: string | null;
  src: string;
  format: string;
  outcome: 'ok' | 'error';
  dims: { width: number; height: number } | null;
  error: unknown;
}

/** 创建带实时解码观测的内存宿主：由 `<img>` 的 src 加载管线自动触发真实解码器与 load/error 回调 */
function createObservedImageDiffHost(blobRegistry: ReadonlyMap<string, Blob>) {
  const attempts: ObservedImgDecodeAttempt[] = [];
  const host = createInMemorySvelteRenderer({
    onImgDecode: async (imgEl) => {
      const src = imgEl.attributes.get('src') ?? '';
      const testId = imgEl.attributes.get('data-testid') ?? null;
      const blob = blobRegistry.get(src);
      if (!blob) {
        const missingErr = new Error(`Missing Blob for img src="${src}"`);
        attempts.push({
          imgEl,
          testId,
          src,
          format: 'unknown',
          outcome: 'error',
          dims: null,
          error: missingErr,
        });
        throw missingErr;
      }
      const format = inferFormatFromMime(blob.type);
      const bytes = new Uint8Array(await blob.arrayBuffer());
      try {
        const dims = decodeImageDimensionsFromBytes(format, bytes);
        attempts.push({
          imgEl,
          testId,
          src,
          format,
          outcome: 'ok',
          dims,
          error: null,
        });
        return dims;
      } catch (err) {
        attempts.push({
          imgEl,
          testId,
          src,
          format,
          outcome: 'error',
          dims: null,
          error: err,
        });
        throw err;
      }
    },
  });
  return { host, attempts };
}

describe('a15 UI Acceptance', () => {
  afterEach(() => {
    setIpcTransportAdapter(null);
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
  });

  it('a15: verifies real full decoding across 6 formats, rejects 33-byte truncated PNG, validates img.decode()/natural dimensions, error fallback, SVG blocking, and media.release cleanup', async () => {
    for (const fmt of ['png', 'jpg', 'jpeg', 'svg', 'webp', 'gif', 'ico']) {
      expect(SUPPORTED_IMAGE_FORMATS).toContain(fmt);
    }

    const samples = buildRealSixFormatSamples();
    expect(samples).toHaveLength(6);

    // 1. 10F P0-10 & P0-13 显式验证：真实完整样本全格式通过真实解码器完整像素解码，截断样本必被拒绝
    const truncatedPng33 = makeTruncatedPngHeaderOnly(4, 3);
    expect(truncatedPng33.byteLength).toBe(33);
    expect(() => decodeImageDimensionsFromBytes('png', truncatedPng33)).toThrow(
      /PNG real decoder \(ffmpeg\) failed|Truncated PNG|missing IEND/,
    );

    // 截断 JPEG（缺失 EOI）、截断 GIF（缺失 0x3B Trailer）与仅有 VP8X 头的截断 WebP 均必被拒绝
    const jpgFull = samples.find((s) => s.format === 'jpg')!.head.bytes;
    expect(() =>
      decodeImageDimensionsFromBytes('jpg', jpgFull.subarray(0, jpgFull.byteLength - 2)),
    ).toThrow(/JPG real decoder \(ffmpeg\) failed|Incomplete (?:or empty )?JPEG|Truncated JPEG/);

    const gifFull = samples.find((s) => s.format === 'gif')!.head.bytes;
    expect(() =>
      decodeImageDimensionsFromBytes('gif', gifFull.subarray(0, gifFull.byteLength - 1)),
    ).toThrow(/GIF real decoder \(ffmpeg\) failed|Incomplete GIF/);

    const webpFull = samples.find((s) => s.format === 'webp')!.head.bytes;
    expect(() => decodeImageDimensionsFromBytes('webp', webpFull.subarray(0, 30))).toThrow(
      /WebP real decoder \(dwebp\) failed|Truncated WebP|Incomplete WebP/,
    );

    // 内嵌 33 字节截断 PNG 的伪造 ICO 也必被真实解码器拒绝
    const badIcoBytes = new Uint8Array(6 + 16 + truncatedPng33.byteLength);
    badIcoBytes.set([0x00, 0x00, 0x01, 0x00, 0x01, 0x00], 0);
    badIcoBytes.set([4, 3, 0, 0, 1, 0, 32, 0, 33, 0, 0, 0, 22, 0, 0, 0], 6);
    badIcoBytes.set(truncatedPng33, 22);
    expect(() => decodeImageDimensionsFromBytes('ico', badIcoBytes)).toThrow(
      /ICO real decoder \(ffmpeg\) failed|Truncated PNG|missing IEND/,
    );

    // 2. 六类格式 HEAD / Index / Working Tree 三版本双基准四侧真实解码与字节校验
    for (const sample of samples) {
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

    // 3. 体积增减与新增/删除缺侧渲染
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

    // 4. SVG 内联脚本、事件属性、实体注入与外链阻断 + 未审计 blob: 拒绝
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

    // 5. 10F P0-10 客户端真实挂载 ImageDiff.svelte：验证 img.decode() / 自然尺寸校验、截断 PNG 解码失败错误态与切文件/关仓 media.release:<handle> IPC 显式释放
    const capturedIpcCalls: Array<{ command: string; args?: Record<string, unknown> }> = [];
    setIpcTransportAdapter({
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        capturedIpcCalls.push({ command, args });
        const empty: unknown = undefined;
        return empty as T;
      },
    });

    const blobRegistry = new Map<string, Blob>();
    let mockBlobSeq = 0;
    const revokedMockUrls: string[] = [];
    vi.spyOn(URL, 'createObjectURL').mockImplementation((obj: Blob | MediaSource) => {
      mockBlobSeq += 1;
      const url = `blob:a15-mount/${mockBlobSeq}`;
      if (obj instanceof Blob) {
        blobRegistry.set(url, obj);
      }
      return url;
    });
    vi.spyOn(URL, 'revokeObjectURL').mockImplementation((url: string) => {
      revokedMockUrls.push(url);
    });

    const { host, attempts } = createObservedImageDiffHost(blobRegistry);

    // 验证内存渲染器在未配置真实解码管线时绝不凭空硬填自然宽高，且解码必失败
    const unconfiguredHost = createInMemorySvelteRenderer();
    const unconfiguredRoot = unconfiguredHost.createHostRoot();
    const bareImg = unconfiguredHost.renderer.createElement('img');
    unconfiguredHost.renderer.insert(unconfiguredRoot, bareImg, null);
    unconfiguredHost.renderer.setAttribute(bareImg, 'src', 'blob:unconfigured-decoder');
    await unconfiguredHost.waitForImageLoads();
    expect(bareImg.naturalWidth).toBe(0);
    expect(bareImg.naturalHeight).toBe(0);
    expect(bareImg.complete).toBe(true);
    await expect(bareImg.decode()).rejects.toThrow(/No real image decoder pipeline configured/);

    const ClientImageDiff = await compileClientSvelteComponent<{
      diff: DiffResponse;
      resolvePreview?: (ctx: ImagePreviewRequestContext) => Promise<ResolvePreviewResult | null>;
    }>('src/components/diff-viewer/ImageDiff.svelte', host.renderer);

    const pngOld = makeValidPng(4, 3, [0x20, 0x60, 0xd0, 0xff]);
    const pngNew = makeValidPng(8, 6, [0x16, 0xa3, 0x4a, 0xff]);
    const file1Diff = makeImageDiffResponse({
      repoId: 'repo-a15-mount',
      repoPath: 'assets/file1.png',
      sourceFingerprint: 'sha256:file1',
      imageDiff: {
        oldSide: {
          fingerprint: 'fp-f1-old',
          previewHandle: 'preview://repo-a15-mount/v1-1/old/file1',
          width: 4,
          height: 3,
          byteSize: pngOld.byteLength,
          format: 'png',
        },
        newSide: {
          fingerprint: 'fp-f1-new',
          previewHandle: 'preview://repo-a15-mount/v1-1/new/file1',
          width: 8,
          height: 6,
          byteSize: pngNew.byteLength,
          format: 'png',
        },
      },
    });

    const diffStore = writable<DiffResponse>(file1Diff);
    const diffSignal = fromStore(diffStore);
    const root = host.createHostRoot();

    // 不传自定义 releasePreview，强制走生产默认 defaultReleaseImagePreview -> action_dispatch("media.release:<handle>")
    const mounted = mount(ClientImageDiff, {
      target: root,
      renderer: host.renderer,
      props: {
        get diff() {
          return diffSignal.current;
        },
        resolvePreview: async (ctx) => {
          if (ctx.previewHandle === 'preview://repo-a15-mount/v2-2/old/truncated-33') {
            return { bytes: truncatedPng33, mimeType: 'image/png' };
          }
          return {
            bytes: ctx.side === 'old' ? pngOld : pngNew,
            mimeType: 'image/png',
          };
        },
      },
    });
    await host.waitForImageLoads();

    // 有效完整 PNG 由 <img> 自动触发真实解码管线完成加载，自然尺寸完全来自真实解码器输出
    const oldImg = host.findByTestId(root, 'image-diff-img-old');
    const newImg = host.findByTestId(root, 'image-diff-img-new');
    expect(oldImg).not.toBeNull();
    expect(newImg).not.toBeNull();
    await oldImg!.decode();
    await newImg!.decode();
    expect(oldImg!.complete).toBe(true);
    expect(newImg!.complete).toBe(true);
    expect(oldImg!.naturalWidth).toBe(4);
    expect(oldImg!.naturalHeight).toBe(3);
    expect(newImg!.naturalWidth).toBe(8);
    expect(newImg!.naturalHeight).toBe(6);

    // 切换文件到包含 33 字节截断 PNG 的文件 2：旧文件双侧句柄必须通过 media.release:<handle> 释放
    const attemptsBeforeTruncated = attempts.length;
    diffSignal.current = makeImageDiffResponse({
      repoId: 'repo-a15-mount',
      repoPath: 'assets/corrupted.png',
      stateVersion: 2,
      indexVersion: 2,
      sourceFingerprint: 'sha256:corrupted',
      imageDiff: {
        oldSide: {
          fingerprint: 'fp-corrupt-old',
          previewHandle: 'preview://repo-a15-mount/v2-2/old/truncated-33',
          width: 4,
          height: 3,
          byteSize: truncatedPng33.byteLength,
          format: 'png',
        },
        newSide: null,
      },
    });
    await host.waitForImageLoads();

    const releasedActionIdsAfterSwitch = capturedIpcCalls
      .filter((call) => call.command === IPC_COMMANDS.ACTION_DISPATCH)
      .map((call) => call.args?.actionId);
    expect(releasedActionIdsAfterSwitch).toContain(
      'media.release:preview://repo-a15-mount/v1-1/old/file1',
    );
    expect(releasedActionIdsAfterSwitch).toContain(
      'media.release:preview://repo-a15-mount/v1-1/new/file1',
    );

    // 33 字节截断 PNG 由真实解码失败自动触发 <img> error 回调，组件自主切入可见错误态（严禁测试代派发 error）
    const truncatedAttempts = attempts.slice(attemptsBeforeTruncated);
    expect(truncatedAttempts).toHaveLength(1);
    expect(truncatedAttempts[0].outcome).toBe('error');
    expect(String(truncatedAttempts[0].error)).toMatch(
      /PNG real decoder \(ffmpeg\) failed|Truncated PNG|missing IEND/,
    );
    expect(truncatedAttempts[0].imgEl.naturalWidth).toBe(0);
    expect(truncatedAttempts[0].imgEl.naturalHeight).toBe(0);
    expect(truncatedAttempts[0].imgEl.complete).toBe(true);
    await expect(truncatedAttempts[0].imgEl.decode()).rejects.toThrow(
      /PNG real decoder \(ffmpeg\) failed|Truncated PNG|missing IEND/,
    );
    expect(host.findByTestId(root, 'image-diff-side-error-old')).not.toBeNull();
    expect(host.findByTestId(root, 'image-diff-img-old')).toBeNull();

    // 模拟关闭仓库卸载组件：当前活跃预览句柄同样通过 media.release:<handle> 显式释放并回收全部 Object URL
    await unmount(mounted);
    await flushMicrotasks();

    const allReleasedActionIds = capturedIpcCalls
      .filter((call) => call.command === IPC_COMMANDS.ACTION_DISPATCH)
      .map((call) => call.args?.actionId);
    expect(allReleasedActionIds).toContain(
      'media.release:preview://repo-a15-mount/v2-2/old/truncated-33',
    );
    expect(revokedMockUrls.length).toBeGreaterThanOrEqual(2);
  }, 30_000);

  it('a15: verifies true bitstream/payload decoding across 6 formats including BMP-in-ICO, rejects valid-header-and-trailer corrupted pixel payloads, and triggers ImageDiff error fallback (10I R2 P0-13)', async () => {
    // 1. ICO 同时支持真实解码内嵌 PNG 与内嵌 BMP (BITMAPINFOHEADER + XOR/AND 像素载荷)
    const validBmpIco = makeValidBmpIco([
      [16, 16, [0x25, 0x63, 0xeb, 0xff]],
      [32, 32, [0x16, 0xa3, 0x4a, 0xff]],
    ]);
    expect(decodeImageDimensionsFromBytes('ico', validBmpIco)).toEqual({
      width: 32,
      height: 32,
    });

    // 2. 缺失 IDAT（仅合法 IHDR + IEND）的空壳 PNG 必须被拒绝
    const emptyShellPng = makeEmptyShellPngNoIdat(4, 3);
    expect(emptyShellPng.byteLength).toBe(45);
    expect(() => decodeImageDimensionsFromBytes('png', emptyShellPng)).toThrow(
      /PNG real decoder \(ffmpeg\) failed|missing IDAT/,
    );

    // 3. 保留合法文件头与文件尾、仅破坏压缩像素/位流数据的六格式损坏反例均必须解码失败
    const corruptZlibPng = makeCorruptedPngValidHeaderAndIend(4, 3);
    expect(() => decodeImageDimensionsFromBytes('png', corruptZlibPng)).toThrow();

    const corruptScanlinePng = makeCorruptedPngInvalidScanlineFilter(4, 3);
    expect(() => decodeImageDimensionsFromBytes('png', corruptScanlinePng)).toThrow(
      /PNG real decoder \(ffmpeg\) failed|Invalid PNG scanline filter/,
    );

    const corruptEntropyJpeg = makeCorruptedJpegValidHeadersAndEoi(6, 5);
    // 确认反例确实保留了合法 SOI (FF D8) 与 EOI (FF D9)
    expect(corruptEntropyJpeg[0]).toBe(0xff);
    expect(corruptEntropyJpeg[1]).toBe(0xd8);
    expect(corruptEntropyJpeg[corruptEntropyJpeg.byteLength - 2]).toBe(0xff);
    expect(corruptEntropyJpeg[corruptEntropyJpeg.byteLength - 1]).toBe(0xd9);
    expect(() => decodeImageDimensionsFromBytes('jpg', corruptEntropyJpeg)).toThrow(
      /JPG real decoder \(ffmpeg\) failed|Invalid JPEG Huffman code|Truncated JPEG|padding/,
    );

    const corruptLzwGif = makeCorruptedGifValidHeaderAndTrailer(4, 3);
    expect(corruptLzwGif[corruptLzwGif.byteLength - 1]).toBe(0x3b);
    expect(() => decodeImageDimensionsFromBytes('gif', corruptLzwGif)).toThrow(
      /GIF real decoder \(ffmpeg\) failed|Invalid GIF LZW code|GIF LZW/,
    );

    const corruptVp8lWebp = makeCorruptedWebpValidHeaderAndPayload(4, 4);
    expect(() => decodeImageDimensionsFromBytes('webp', corruptVp8lWebp)).toThrow(
      /WebP real decoder \(dwebp\) failed|BITSTREAM_ERROR/,
    );

    // ICO 内嵌损坏 PNG（保留合法 PNG 头尾但破坏 IDAT）与内嵌截断 BMP 均必须解码失败
    const corruptPngIco = new Uint8Array(6 + 16 + corruptZlibPng.byteLength);
    corruptPngIco.set([0x00, 0x00, 0x01, 0x00, 0x01, 0x00], 0);
    corruptPngIco.set(
      [
        4,
        3,
        0,
        0,
        1,
        0,
        32,
        0,
        corruptZlibPng.byteLength & 0xff,
        (corruptZlibPng.byteLength >>> 8) & 0xff,
        0,
        0,
        22,
        0,
        0,
        0,
      ],
      6,
    );
    corruptPngIco.set(corruptZlibPng, 22);
    expect(() => decodeImageDimensionsFromBytes('ico', corruptPngIco)).toThrow();

    const corruptBmpIco = makeCorruptedBmpIco(16, 16);
    expect(() => decodeImageDimensionsFromBytes('ico', corruptBmpIco)).toThrow(
      /ICO real decoder \(ffmpeg\) failed|Truncated ICO embedded BMP/,
    );

    // SVG 完整安全策略审计（保留合法 <svg width height>...</svg> 外壳但含危险脚本/SMIL/DOCTYPE/xml:base/data URI 必拒）
    const encoder = new TextEncoder();
    for (const unsafeSvg of [
      '<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24"><script>alert(1)</script></svg>',
      '<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" onload="x()"><rect width="24" height="24"/></svg>',
      '<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24"><animate attributeName="x" from="0" to="10" dur="1s"/></svg>',
      '<!DOCTYPE svg><svg xmlns="http://www.w3.org/2000/svg" width="24" height="24"><rect width="24" height="24"/></svg>',
      '<svg xmlns="http://www.w3.org/2000/svg" xml:base="https://evil.example/" width="24" height="24"><rect width="24" height="24"/></svg>',
      '<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24"><image href="data:image/png;base64,AAAA" width="24" height="24"/></svg>',
    ]) {
      expect(() => decodeImageDimensionsFromBytes('svg', encoder.encode(unsafeSvg))).toThrow(
        /SVG security policy violation/,
      );
    }

    // 4. 客户端真实挂载 ImageDiff.svelte：验证保留合法头尾但破坏压缩像素数据的 PNG/JPEG 解码必败并稳定落入受控错误回退态
    const capturedIpcCalls: Array<{ command: string; args?: Record<string, unknown> }> = [];
    setIpcTransportAdapter({
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        capturedIpcCalls.push({ command, args });
        const empty: unknown = undefined;
        return empty as T;
      },
    });

    const blobRegistry = new Map<string, Blob>();
    let mockBlobSeq = 0;
    vi.spyOn(URL, 'createObjectURL').mockImplementation((obj: Blob | MediaSource) => {
      mockBlobSeq += 1;
      const url = `blob:a15-corrupt-payload/${mockBlobSeq}`;
      if (obj instanceof Blob) {
        blobRegistry.set(url, obj);
      }
      return url;
    });
    vi.spyOn(URL, 'revokeObjectURL').mockImplementation(() => undefined);

    const { host, attempts } = createObservedImageDiffHost(blobRegistry);

    const ClientImageDiff = await compileClientSvelteComponent<{
      diff: DiffResponse;
      resolvePreview?: (ctx: ImagePreviewRequestContext) => Promise<ResolvePreviewResult | null>;
    }>('src/components/diff-viewer/ImageDiff.svelte', host.renderer);

    const payloadTable: Record<string, { bytes: Uint8Array; mimeType: string }> = {
      'preview://repo-p013/v1-1/old/corrupt-zlib-png': {
        bytes: corruptZlibPng,
        mimeType: 'image/png',
      },
      'preview://repo-p013/v2-2/old/corrupt-scanline-png': {
        bytes: corruptScanlinePng,
        mimeType: 'image/png',
      },
      'preview://repo-p013/v3-3/old/corrupt-entropy-jpg': {
        bytes: corruptEntropyJpeg,
        mimeType: 'image/jpeg',
      },
    };

    const diffStore = writable<DiffResponse>(
      makeImageDiffResponse({
        repoId: 'repo-p013',
        repoPath: 'assets/corrupt_zlib.png',
        stateVersion: 1,
        indexVersion: 1,
        sourceFingerprint: 'sha256:corrupt-zlib-png',
        imageDiff: {
          oldSide: {
            fingerprint: 'fp-corrupt-zlib-png',
            previewHandle: 'preview://repo-p013/v1-1/old/corrupt-zlib-png',
            width: 4,
            height: 3,
            byteSize: corruptZlibPng.byteLength,
            format: 'png',
          },
          newSide: null,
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
        resolvePreview: async (ctx) => payloadTable[ctx.previewHandle] ?? null,
      },
    });
    await host.waitForImageLoads();

    // 4a) 合法头尾 + 破坏 zlib IDAT 的 PNG：真实解码失败自动触发 <img> error 并切入受控错误态
    expect(attempts).toHaveLength(1);
    expect(attempts[0].outcome).toBe('error');
    expect(attempts[0].imgEl.naturalWidth).toBe(0);
    expect(attempts[0].imgEl.naturalHeight).toBe(0);
    await expect(attempts[0].imgEl.decode()).rejects.toThrow();
    expect(host.findByTestId(root, 'image-diff-side-error-old')).not.toBeNull();
    expect(host.findByTestId(root, 'image-diff-img-old')).toBeNull();

    // 4b) 合法头尾 + 合法 zlib 但破坏扫描线滤波字节的 PNG：真实解码失败自动触发 <img> error 并回退错误态
    diffSignal.current = makeImageDiffResponse({
      repoId: 'repo-p013',
      repoPath: 'assets/corrupt_scanline.png',
      stateVersion: 2,
      indexVersion: 2,
      sourceFingerprint: 'sha256:corrupt-scanline-png',
      imageDiff: {
        oldSide: {
          fingerprint: 'fp-corrupt-scanline-png',
          previewHandle: 'preview://repo-p013/v2-2/old/corrupt-scanline-png',
          width: 4,
          height: 3,
          byteSize: corruptScanlinePng.byteLength,
          format: 'png',
        },
        newSide: null,
      },
    });
    await host.waitForImageLoads();

    expect(attempts).toHaveLength(2);
    expect(attempts[1].outcome).toBe('error');
    expect(String(attempts[1].error)).toMatch(
      /PNG real decoder \(ffmpeg\) failed|Invalid PNG scanline filter/,
    );
    expect(attempts[1].imgEl.naturalWidth).toBe(0);
    expect(attempts[1].imgEl.naturalHeight).toBe(0);
    await expect(attempts[1].imgEl.decode()).rejects.toThrow(
      /PNG real decoder \(ffmpeg\) failed|Invalid PNG scanline filter/,
    );
    expect(host.findByTestId(root, 'image-diff-side-error-old')).not.toBeNull();
    expect(host.findByTestId(root, 'image-diff-img-old')).toBeNull();

    // 4c) 合法 SOI/DQT/SOF0/DHT/SOS/EOI 但破坏霍夫曼熵编码位流的 JPEG：真实解码失败自动触发 <img> error 并回退错误态
    diffSignal.current = makeImageDiffResponse({
      repoId: 'repo-p013',
      repoPath: 'assets/corrupt_entropy.jpg',
      stateVersion: 3,
      indexVersion: 3,
      sourceFingerprint: 'sha256:corrupt-entropy-jpg',
      imageDiff: {
        oldSide: {
          fingerprint: 'fp-corrupt-entropy-jpg',
          previewHandle: 'preview://repo-p013/v3-3/old/corrupt-entropy-jpg',
          width: 6,
          height: 5,
          byteSize: corruptEntropyJpeg.byteLength,
          format: 'jpg',
        },
        newSide: null,
      },
    });
    await host.waitForImageLoads();

    expect(attempts).toHaveLength(3);
    expect(attempts[2].outcome).toBe('error');
    expect(String(attempts[2].error)).toMatch(
      /JPG real decoder \(ffmpeg\) failed|Invalid JPEG Huffman code/,
    );
    expect(attempts[2].imgEl.naturalWidth).toBe(0);
    expect(attempts[2].imgEl.naturalHeight).toBe(0);
    await expect(attempts[2].imgEl.decode()).rejects.toThrow(
      /JPG real decoder \(ffmpeg\) failed|Invalid JPEG Huffman code/,
    );
    expect(host.findByTestId(root, 'image-diff-side-error-old')).not.toBeNull();
    expect(host.findByTestId(root, 'image-diff-img-old')).toBeNull();

    await unmount(mounted);
    await flushMicrotasks();

    const releasedIds = capturedIpcCalls
      .filter((call) => call.command === IPC_COMMANDS.ACTION_DISPATCH)
      .map((call) => call.args?.actionId);
    expect(releasedIds).toContain('media.release:preview://repo-p013/v1-1/old/corrupt-zlib-png');
    expect(releasedIds).toContain(
      'media.release:preview://repo-p013/v2-2/old/corrupt-scanline-png',
    );
    expect(releasedIds).toContain('media.release:preview://repo-p013/v3-3/old/corrupt-entropy-jpg');
  }, 30_000);

  it('a15: rejects 32-byte truncated VP8 WebP and truncated PNG/JPG/GIF/ICO via real decoders without 1x1 fake green, enforces standard XML 1.0 SVG validation via xmllint, checks Windows .exe binary compatibility, and auto-triggers visible ImageDiff error states (P0-13)', async () => {
    // 1. 真实解码器与真实 XML 解析器可用性校验（跨平台兼容 `.exe`）+ 缺失必抛错绝不降级红线断言
    expect(path.basename(resolveRequiredImageDecoderBinary('dwebp'))).toMatch(
      /^dwebp(?:\.exe)?$/i,
    );
    expect(path.basename(resolveRequiredImageDecoderBinary('ffmpeg'))).toMatch(
      /^ffmpeg(?:\.exe)?$/i,
    );
    expect(path.basename(resolveRequiredImageDecoderBinary('xmllint'))).toMatch(
      /^xmllint(?:\.exe)?$/i,
    );
    expect(() =>
      resolveRequiredImageDecoderBinary('dwebp', ['/nonexistent-turret-decoder-dir']),
    ).toThrow(/Required real image decoder "dwebp" is not available/);
    expect(() => resolveRequiredImageDecoderBinary('ffmpeg', [])).toThrow(
      /Required real image decoder "ffmpeg" is not available/,
    );
    expect(() =>
      resolveRequiredImageDecoderBinary('xmllint', ['/nonexistent-turret-decoder-dir']),
    ).toThrow(/Required real image decoder "xmllint" is not available/);

    // 1b. Windows `.exe` 解码器路径定位兼容性回归（dwebp.exe / ffmpeg.exe / xmllint.exe），且绝不破坏 POSIX 语义
    const tempWinBinDir = fs.mkdtempSync(path.join(os.tmpdir(), 'turret-a15-winbin-'));
    try {
      for (const exeName of ['dwebp.exe', 'ffmpeg.exe', 'xmllint.exe']) {
        fs.writeFileSync(path.join(tempWinBinDir, exeName), 'stub-win32-binary');
      }
      expect(
        path.basename(
          resolveRequiredImageDecoderBinary('dwebp', [tempWinBinDir], { platform: 'win32' }),
        ),
      ).toMatch(/^dwebp\.exe$/i);
      expect(
        path.basename(
          resolveRequiredImageDecoderBinary('ffmpeg', [tempWinBinDir], { platform: 'win32' }),
        ),
      ).toMatch(/^ffmpeg\.exe$/i);
      expect(
        path.basename(
          resolveRequiredImageDecoderBinary('xmllint', [tempWinBinDir], { platform: 'win32' }),
        ),
      ).toMatch(/^xmllint\.exe$/i);
      expect(() =>
        resolveRequiredImageDecoderBinary('xmllint', [], { platform: 'win32' }),
      ).toThrow(/Required real image decoder "xmllint" is not available/);
      // POSIX 模式下不应把仅有 `.exe` 后缀的文件误认为 POSIX 无后缀可执行文件
      expect(() =>
        resolveRequiredImageDecoderBinary('dwebp', [tempWinBinDir], { platform: 'darwin' }),
      ).toThrow(/Required real image decoder "dwebp" is not available/);
    } finally {
      fs.rmSync(tempWinBinDir, { recursive: true, force: true });
    }

    // 2. 构造五类位图截断反例（含 32 字节截断 VP8 WebP，全部保留合法文件头魔数以确保穿透至真实像素解码）
    const samples = buildRealSixFormatSamples();
    const truncatedVp8Webp32 = makeTruncatedVp8Webp32();
    expect(TRUNCATED_VP8_WEBP_32_HEX).toBe(
      '524946461800000057454250565038200c0000005000009d012a010001000000',
    );
    expect(truncatedVp8Webp32.byteLength).toBe(32);

    const pngValid = samples.find((s) => s.format === 'png')!.index.bytes;
    const truncatedPngMid = pngValid.subarray(0, 48);

    const jpgValid = samples.find((s) => s.format === 'jpg')!.worktree.bytes;
    const truncatedJpgMid = jpgValid.subarray(0, jpgValid.byteLength - 4);

    const gifValid = samples.find((s) => s.format === 'gif')!.worktree.bytes;
    const truncatedGifMid = gifValid.subarray(0, gifValid.byteLength - 16);

    const icoValid = samples.find((s) => s.format === 'ico')!.index.bytes;
    const truncatedIcoMid = icoValid.subarray(0, icoValid.byteLength - 64);

    // 3. 逐一验证底层真实解码器拒绝全部五类截断反例，绝不返回 1x1 假绿
    expect(() => decodeImageDimensionsFromBytes('webp', truncatedVp8Webp32)).toThrow(
      /WebP real decoder \(dwebp\) failed.*(?:BITSTREAM_ERROR|exit=1)/s,
    );
    expect(() => decodeImageDimensionsFromBytes('png', truncatedPngMid)).toThrow(
      /PNG real decoder \(ffmpeg\) failed/,
    );
    expect(() => decodeImageDimensionsFromBytes('jpg', truncatedJpgMid)).toThrow(
      /JPG real decoder \(ffmpeg\) failed|Incomplete JPEG|Truncated JPEG/,
    );
    expect(() => decodeImageDimensionsFromBytes('gif', truncatedGifMid)).toThrow(
      /GIF real decoder \(ffmpeg\) failed|Truncated GIF|Incomplete GIF/,
    );
    expect(() => decodeImageDimensionsFromBytes('ico', truncatedIcoMid)).toThrow(
      /ICO real decoder \(ffmpeg\) failed|Truncated ICO/,
    );

    // 4. SVG 真实标准 XML 1.0 解析校验（xmllint --nonet）与安全拦截校验：严禁手写正则兜底与假绿
    const encoder = new TextEncoder();
    const validExplicitDimsSvg =
      '<?xml version="1.0" encoding="UTF-8"?><svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><rect width="16" height="16" fill="#2563eb"/></svg>';
    expect(decodeImageDimensionsFromBytes('svg', encoder.encode(validExplicitDimsSvg))).toEqual({
      width: 16,
      height: 16,
    });

    const validViewBoxOnlySvg =
      '<?xml version="1.0" encoding="UTF-8"?><svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 18"><rect width="4" height="4" fill="#2563eb"/></svg>';
    expect(decodeImageDimensionsFromBytes('svg', encoder.encode(validViewBoxOnlySvg))).toEqual({
      width: 24,
      height: 18,
    });

    // 非法 XML 声明（含 `<?xml bad?>` 16x16 原假绿样本）、未闭合/错配标签、重复属性、非法实体与非法根元素全部必被真实 xmllint 拒绝
    const malformedSvgBadDecl =
      '<?xml bad?><svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><rect width="16" height="16" fill="#2563eb"/></svg>';
    const malformedSvgUnclosed =
      '<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><g><rect width="8" height="8"/></svg>';
    const malformedSvgMismatched =
      '<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><g><rect width="8" height="8"/></p></g></svg>';
    const malformedSvgDuplicateAttr =
      '<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" width="16"><rect width="16" height="16"/></svg>';
    const malformedSvgIllegalEntity =
      '<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><text>&unknownEntity;</text></svg>';
    const malformedSvgInvalidRoot =
      '<div><svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><rect width="16" height="16"/></svg></div>';

    for (const malformedSvg of [
      malformedSvgBadDecl,
      '<?xml version="1.0" bogus="1"?><svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><rect width="16" height="16"/></svg>',
      ' <?xml version="1.0"?><svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><rect width="16" height="16"/></svg>',
      malformedSvgUnclosed,
      '<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><rect width="8" height="8">',
      malformedSvgMismatched,
      malformedSvgDuplicateAttr,
      '<svg xmlns="http://www.w3.org/2000/svg" width=16 height="16"><rect/></svg>',
      '<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><rect/></svg><svg/>',
      malformedSvgIllegalEntity,
      '<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><text>a & b</text></svg>',
      malformedSvgInvalidRoot,
      '<svg width="16" height="16"><rect width="16" height="16"/></svg>',
      '<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"',
    ]) {
      expect(() => decodeImageDimensionsFromBytes('svg', encoder.encode(malformedSvg))).toThrow(
        /Malformed SVG XML \(xmllint\)/,
      );
    }

    for (const unsafeSvg of [
      '<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><foreignObject width="16" height="16"><div/></foreignObject></svg>',
      '<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><image href="https://evil.example/x.png" width="16" height="16"/></svg>',
      '<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><image href="//evil.example/x.png" width="16" height="16"/></svg>',
      '<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><a href="javascript:alert(1)"><rect width="16" height="16"/></a></svg>',
    ]) {
      expect(() => decodeImageDimensionsFromBytes('svg', encoder.encode(unsafeSvg))).toThrow(
        /SVG security policy violation/,
      );
    }

    // 5. 客户端真实挂载 ImageDiff.svelte：验证五类截断位图 + 合法 SVG 正例 + 全量畸形 SVG 反例（由真实解码/解析管线自主驱动 load/error，零手动 dispatchEvent）
    const capturedIpcCalls: Array<{ command: string; args?: Record<string, unknown> }> = [];
    setIpcTransportAdapter({
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        capturedIpcCalls.push({ command, args });
        const empty: unknown = undefined;
        return empty as T;
      },
    });

    const blobRegistry = new Map<string, Blob>();
    let mockBlobSeq = 0;
    vi.spyOn(URL, 'createObjectURL').mockImplementation((obj: Blob | MediaSource) => {
      mockBlobSeq += 1;
      const url = `blob:a15-truncated-real-decode/${mockBlobSeq}`;
      if (obj instanceof Blob) {
        blobRegistry.set(url, obj);
      }
      return url;
    });
    vi.spyOn(URL, 'revokeObjectURL').mockImplementation(() => undefined);

    const { host, attempts } = createObservedImageDiffHost(blobRegistry);

    const ClientImageDiff = await compileClientSvelteComponent<{
      diff: DiffResponse;
      resolvePreview?: (ctx: ImagePreviewRequestContext) => Promise<ResolvePreviewResult | null>;
    }>('src/components/diff-viewer/ImageDiff.svelte', host.renderer);

    type MountedDecodeCase =
      | {
          id: string;
          format: 'webp' | 'png' | 'jpg' | 'gif' | 'ico' | 'svg';
          mimeType: string;
          bytes: Uint8Array;
          declaredWidth: number;
          declaredHeight: number;
          expectValid: true;
          expectedWidth: number;
          expectedHeight: number;
        }
      | {
          id: string;
          format: 'webp' | 'png' | 'jpg' | 'gif' | 'ico' | 'svg';
          mimeType: string;
          bytes: Uint8Array;
          declaredWidth: number;
          declaredHeight: number;
          expectValid: false;
          expectedErrorRe: RegExp;
        };

    const mountedCases: ReadonlyArray<MountedDecodeCase> = [
      // 五类截断位图反例
      {
        id: 'truncated-vp8-webp-32',
        format: 'webp',
        mimeType: 'image/webp',
        bytes: truncatedVp8Webp32,
        declaredWidth: 1,
        declaredHeight: 1,
        expectValid: false,
        expectedErrorRe: /WebP real decoder \(dwebp\) failed/,
      },
      {
        id: 'truncated-png-mid',
        format: 'png',
        mimeType: 'image/png',
        bytes: truncatedPngMid,
        declaredWidth: 8,
        declaredHeight: 6,
        expectValid: false,
        expectedErrorRe: /PNG real decoder \(ffmpeg\) failed/,
      },
      {
        id: 'truncated-jpg-mid',
        format: 'jpg',
        mimeType: 'image/jpeg',
        bytes: truncatedJpgMid,
        declaredWidth: 20,
        declaredHeight: 16,
        expectValid: false,
        expectedErrorRe: /JPG real decoder \(ffmpeg\) failed|Incomplete JPEG|Truncated JPEG/,
      },
      {
        id: 'truncated-gif-mid',
        format: 'gif',
        mimeType: 'image/gif',
        bytes: truncatedGifMid,
        declaredWidth: 10,
        declaredHeight: 7,
        expectValid: false,
        expectedErrorRe: /GIF real decoder \(ffmpeg\) failed|Truncated GIF|Incomplete GIF/,
      },
      {
        id: 'truncated-ico-mid',
        format: 'ico',
        mimeType: 'image/x-icon',
        bytes: truncatedIcoMid,
        declaredWidth: 32,
        declaredHeight: 32,
        expectValid: false,
        expectedErrorRe: /ICO real decoder \(ffmpeg\) failed|Truncated ICO/,
      },
      // 合法 SVG 正例（显式宽高 + 纯 viewBox，均须通过 xmllint 并由真实解码管线自动回写精确自然尺寸）
      {
        id: 'valid-svg-explicit-16x16',
        format: 'svg',
        mimeType: 'image/svg+xml',
        bytes: encoder.encode(validExplicitDimsSvg),
        declaredWidth: 16,
        declaredHeight: 16,
        expectValid: true,
        expectedWidth: 16,
        expectedHeight: 16,
      },
      {
        id: 'valid-svg-viewbox-24x18',
        format: 'svg',
        mimeType: 'image/svg+xml',
        bytes: encoder.encode(validViewBoxOnlySvg),
        declaredWidth: 24,
        declaredHeight: 18,
        expectValid: true,
        expectedWidth: 24,
        expectedHeight: 18,
      },
      // 畸形 SVG 反例（全部穿透静态安全审计至 <img> 加载，必须被真实 xmllint 拒绝并由 <img> error 回调自动进入可见错误态）
      {
        id: 'svg-bad-xml-declaration',
        format: 'svg',
        mimeType: 'image/svg+xml',
        bytes: encoder.encode(malformedSvgBadDecl),
        declaredWidth: 16,
        declaredHeight: 16,
        expectValid: false,
        expectedErrorRe: /Malformed SVG XML \(xmllint\)/,
      },
      {
        id: 'svg-unclosed-tag',
        format: 'svg',
        mimeType: 'image/svg+xml',
        bytes: encoder.encode(malformedSvgUnclosed),
        declaredWidth: 16,
        declaredHeight: 16,
        expectValid: false,
        expectedErrorRe: /Malformed SVG XML \(xmllint\)/,
      },
      {
        id: 'svg-mismatched-tag',
        format: 'svg',
        mimeType: 'image/svg+xml',
        bytes: encoder.encode(malformedSvgMismatched),
        declaredWidth: 16,
        declaredHeight: 16,
        expectValid: false,
        expectedErrorRe: /Malformed SVG XML \(xmllint\)/,
      },
      {
        id: 'svg-duplicate-attribute',
        format: 'svg',
        mimeType: 'image/svg+xml',
        bytes: encoder.encode(malformedSvgDuplicateAttr),
        declaredWidth: 16,
        declaredHeight: 16,
        expectValid: false,
        expectedErrorRe: /Malformed SVG XML \(xmllint\)/,
      },
      {
        id: 'svg-illegal-entity',
        format: 'svg',
        mimeType: 'image/svg+xml',
        bytes: encoder.encode(malformedSvgIllegalEntity),
        declaredWidth: 16,
        declaredHeight: 16,
        expectValid: false,
        expectedErrorRe: /Malformed SVG XML \(xmllint\)/,
      },
      {
        id: 'svg-invalid-root-element',
        format: 'svg',
        mimeType: 'image/svg+xml',
        bytes: encoder.encode(malformedSvgInvalidRoot),
        declaredWidth: 16,
        declaredHeight: 16,
        expectValid: false,
        expectedErrorRe: /Malformed SVG XML \(xmllint\)/,
      },
    ];

    const payloadByHandle = new Map<string, ResolvePreviewResult>();
    const makeDiffForCase = (
      item: MountedDecodeCase,
      ver: number,
    ): { diff: DiffResponse; handle: string } => {
      const handle = `preview://repo-p013-trunc/v${ver}-${ver}/old/${item.id}`;
      payloadByHandle.set(handle, {
        bytes: item.bytes,
        mimeType: item.mimeType,
      });
      return {
        handle,
        diff: makeImageDiffResponse({
          repoId: 'repo-p013-trunc',
          repoPath: `assets/${item.id}.${item.format}`,
          displayPath: `assets/${item.id}.${item.format}`,
          stateVersion: ver,
          indexVersion: ver,
          sourceFingerprint: `sha256:${item.id}`,
          imageDiff: {
            oldSide: {
              fingerprint: `fp:${item.id}`,
              previewHandle: handle,
              width: item.declaredWidth,
              height: item.declaredHeight,
              byteSize: item.bytes.byteLength,
              format: item.format,
            },
            newSide: null,
          },
        }),
      };
    };

    const first = makeDiffForCase(mountedCases[0], 1);
    const diffStore = writable<DiffResponse>(first.diff);
    const diffSignal = fromStore(diffStore);
    const root = host.createHostRoot();
    const expectedReleasedHandles: string[] = [first.handle];

    const mounted = mount(ClientImageDiff, {
      target: root,
      renderer: host.renderer,
      props: {
        get diff() {
          return diffSignal.current;
        },
        resolvePreview: async (ctx) => payloadByHandle.get(ctx.previewHandle) ?? null,
      },
    });

    for (let idx = 0; idx < mountedCases.length; idx += 1) {
      const item = mountedCases[idx];
      const beforeCount = attempts.length;
      if (idx > 0) {
        const next = makeDiffForCase(item, idx + 1);
        expectedReleasedHandles.push(next.handle);
        diffSignal.current = next.diff;
      }
      await host.waitForImageLoads();

      const newAttempts = attempts.slice(beforeCount);
      expect(newAttempts, `Expected 1 real decode attempt for ${item.id}`).toHaveLength(1);
      const attempt = newAttempts[0];

      if (item.expectValid) {
        expect(attempt.outcome, `Expected real decode success for ${item.id}`).toBe('ok');
        const imgEl = host.findByTestId(root, 'image-diff-img-old');
        expect(imgEl, `Expected rendered <img> for valid ${item.id}`).not.toBeNull();
        await imgEl!.decode();
        expect(imgEl!.complete).toBe(true);
        expect(imgEl!.naturalWidth).toBe(item.expectedWidth);
        expect(imgEl!.naturalHeight).toBe(item.expectedHeight);
        expect(host.findByTestId(root, 'image-diff-side-error-old')).toBeNull();
      } else {
        expect(attempt.outcome, `Expected real decode failure for ${item.id}`).toBe('error');
        expect(String(attempt.error), `Unexpected decode error for ${item.id}`).toMatch(
          item.expectedErrorRe,
        );
        expect(attempt.imgEl.naturalWidth).toBe(0);
        expect(attempt.imgEl.naturalHeight).toBe(0);
        expect(attempt.imgEl.complete).toBe(true);
        await expect(attempt.imgEl.decode()).rejects.toThrow(item.expectedErrorRe);

        // 全程不调用 host.dispatchEvent(..., 'error')：完全由 <img> 自身解码失败回调触发 ImageDiff 可见错误态
        const errorPanel = host.findByTestId(root, 'image-diff-side-error-old');
        expect(errorPanel, `Expected visible error state for ${item.id}`).not.toBeNull();
        expect(host.getTextContent(errorPanel!).trim().length).toBeGreaterThan(0);
        expect(host.findByTestId(root, 'image-diff-img-old')).toBeNull();
      }
    }

    await unmount(mounted);
    await flushMicrotasks();

    const releasedIds = capturedIpcCalls
      .filter((call) => call.command === IPC_COMMANDS.ACTION_DISPATCH)
      .map((call) => call.args?.actionId);
    for (const handle of expectedReleasedHandles) {
      expect(releasedIds).toContain(`media.release:${handle}`);
    }
  }, 30_000);
});
