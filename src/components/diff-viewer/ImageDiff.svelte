<script module lang="ts">
  // 图片差异可视化对比（10F.2）纯逻辑：格式白名单、SVG/来源安全审计、体积尺寸变化计算与预览会话生命周期管理
  import {
    IPC_COMMANDS,
    getIpcTransportAdapter,
    invokeCommand,
    isTauriRuntime,
    normalizeCommandError,
    type DiffBasis,
    type DiffResponse,
    type ImageDiffMetadata,
    type ImageSideMetadata,
  } from '$lib/ipc';
  import { formatByteSize } from './UnifiedDiff.svelte';

  /** 支持可视化并排预览的六类图片格式常量（含 jpg/jpeg 双扩展名） */
  export const SUPPORTED_IMAGE_FORMATS = [
    'png',
    'jpg',
    'jpeg',
    'svg',
    'webp',
    'gif',
    'ico',
  ] as const;

  const SUPPORTED_IMAGE_FORMAT_SET: ReadonlySet<string> = new Set<string>(
    SUPPORTED_IMAGE_FORMATS,
  );

  /** 单侧图片预览异步请求上下文（绑定完整仓库/路径/基准/版本/指纹与句柄） */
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

  /** 单侧图片预览可选响应元信息（若返回，组件将校验其与当前请求上下文一致性） */
  export interface ImagePreviewPayloadMetadata {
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

  /** resolvePreview 拉取到的单侧原始二进制图片载荷（组件内部统一校验/审计后创建 Object URL） */
  export interface ResolvePreviewResult {
    /** 实际图片二进制字节（非空；SVG 按严格 UTF-8 解码审计，位图校验真实魔数） */
    bytes: Uint8Array | ArrayBuffer;
    /** 媒体 MIME 类型（如 'image/png'、'image/svg+xml'） */
    mimeType?: string;
    /** HTTP/协议 Content-Type 别名（如 'image/png; charset=...'），与 mimeType 二选一即可 */
    contentType?: string;
    /** 可选对账元数据 */
    metadata?: ImagePreviewPayloadMetadata;
  }

  /** 兼容历史命名的类型别名，统一收口到二进制载荷 ResolvePreviewResult */
  export type ImagePreviewResolvedSource = ResolvePreviewResult;

  /**
   * 外部同步注入（previewSources）允许的输入类型：
   * - 推荐传 `ResolvePreviewResult`（原始二进制字节 + mimeType/contentType）；
   * - 亦兼容合法 `data:image/*` 字符串（内部会先解码为真实字节再走同一审计流）；
   * - 严禁直接传未经字节审计的裸 `blob:` 或外部协议字符串（一律拦截）。
   */
  export type ImagePreviewSourceInput = ResolvePreviewResult | string;

  /** 按上下文异步拉取单侧图片原始字节的执行器签名 */
  export type ImagePreviewResolver = (
    ctx: ImagePreviewRequestContext,
  ) => Promise<ResolvePreviewResult | null>;

  /** 释放不再使用的后端图片预览句柄回调签名 */
  export type ImagePreviewReleaser = (
    previewHandle: string,
    ctx?: { repoId?: string },
  ) => void | Promise<void>;

  /** SVG 安全审计结果 */
  export interface SvgSecurityValidationResult {
    safe: boolean;
    reason: string | null;
    violations: string[];
  }

  /** 单侧图片二进制载荷完整审计结果 */
  export interface ImagePreviewAuditResult {
    safe: boolean;
    /** 失败分类：安全拦截（blocked）或字节损坏/空载荷（error） */
    failureKind: 'blocked' | 'error' | null;
    reason: string | null;
    violations: string[];
    canonicalMime: string | null;
    sanitizedBytes: Uint8Array | null;
  }

  /** 图片新旧对比变化摘要 */
  export interface ImageDeltaSummary {
    changeKind: 'modified' | 'added' | 'deleted' | 'empty';
    byteDelta: number | null;
    byteDeltaPercent: number | null;
    byteDeltaText: string;
    dimensionChangeText: string;
  }

  /** ImageDiff 组件入参契约 */
  export interface ImageDiffProps {
    diff: DiffResponse;
    resolvePreview?: ImagePreviewResolver;
    releasePreview?: ImagePreviewReleaser;
    previewSources?: Readonly<Record<string, ImagePreviewSourceInput>>;
  }

  /** 单侧图片预览渲染态枚举 */
  export type ImagePreviewSideStatus =
    | 'missing'
    | 'idle'
    | 'loading'
    | 'ready'
    | 'blocked'
    | 'error';

  /** 迟到句柄响应丢弃原因分类 */
  export type ImagePreviewStaleDropReason =
    | 'disposed'
    | 'missing_session'
    | 'repo_mismatch'
    | 'path_mismatch'
    | 'basis_mismatch'
    | 'stale_state_version'
    | 'stale_index_version'
    | 'fingerprint_mismatch'
    | 'handle_mismatch'
    | 'generation_mismatch';

  /** 单侧图片预览只读状态 */
  export interface ImagePreviewSideState {
    side: 'old' | 'new';
    status: ImagePreviewSideStatus;
    metadata: ImageSideMetadata | null;
    src: string | null;
    errorMessage: string | null;
    securityViolations: string[];
    previewHandle: string | null;
    fingerprint: string | null;
  }

  /** 当前激活图片预览会话身份快照 */
  export interface ImagePreviewSessionContext {
    repoId: string;
    repoPath: string;
    basis: DiffBasis;
    stateVersion: number;
    indexVersion: number;
    sourceFingerprint: string;
  }

  /** 预览会话管理器对外只读状态快照 */
  export interface ImagePreviewSessionState {
    activeContext: ImagePreviewSessionContext | null;
    oldSide: ImagePreviewSideState;
    newSide: ImagePreviewSideState;
    generation: number;
    activeHandles: string[];
    releasedHandles: string[];
    revokedObjectUrls: string[];
    droppedStaleCount: number;
    lastDroppedReason: ImagePreviewStaleDropReason | null;
    disposed: boolean;
  }

  /** 创建图片预览会话管理器选项 */
  export interface ImagePreviewSessionManagerOptions {
    resolvePreview?: ImagePreviewResolver;
    releasePreview?: ImagePreviewReleaser;
    createObjectUrl?: (blob: Blob) => string;
    revokeObjectUrl?: (url: string) => void;
  }

  /** 图片预览会话生命周期管理器接口 */
  export interface ImagePreviewSessionManager {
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

  /** 图片混合改动（重命名 / 权限变化）头部元信息 */
  interface ImageMixedHeaderMeta {
    hasRename: boolean;
    renameText: string | null;
    hasModeChange: boolean;
    modeChangeText: string | null;
  }

  // 安全审计正则（避免在源码中直接拼写危险标签字面量，运行时与标准正则等价）
  const SVG_OPEN_TAG_RE = new RegExp('<' + 'svg(?:[\\s/>]|$)', 'i');
  const SVG_SCRIPT_TAG_RE = new RegExp('<' + 'script\\b', 'i');
  const SVG_FOREIGN_OBJECT_RE = new RegExp('<' + 'foreignobject\\b', 'i');
  const SVG_IFRAME_TAG_RE = new RegExp('<' + 'iframe\\b', 'i');
  const SVG_OBJECT_TAG_RE = new RegExp('<' + 'object\\b', 'i');
  const SVG_EMBED_TAG_RE = new RegExp('<' + 'embed\\b', 'i');
  const SVG_HTML_EMBED_TAG_RE = new RegExp('<' + '(?:meta|base|link|applet)\\b', 'i');
  const SVG_XML_STYLESHEET_RE = /<\?\s*xml-stylesheet\b/i;
  const SVG_DTD_ENTITY_RE = /<!\s*(?:entity\b|doctype\b[^>]*\b(?:system|public)\b)/i;
  const SVG_EVENT_HANDLER_RE = /(?:^|[\s"'/])on[a-z]+\s*=/i;
  const SVG_DANGEROUS_ANIMATE_ATTR_RE =
    /\battributeName\s*=\s*(?:"\s*(?:(?:xlink\s*:\s*)?href|on[a-z]+)\s*"|'\s*(?:(?:xlink\s*:\s*)?href|on[a-z]+)\s*'|(?:xlink\s*:\s*)?href\b|on[a-z]+\b)/i;
  const SVG_JAVASCRIPT_PROTO_RE = /j\s*a\s*v\s*a\s*s\s*c\s*r\s*i\s*p\s*t\s*:/i;
  const SVG_VBSCRIPT_PROTO_RE = /v\s*b\s*s\s*c\s*r\s*i\s*p\s*t\s*:/i;
  const SVG_DATA_HTML_RE =
    /data\s*:\s*(?:text\/html|application\/xhtml\+xml|text\/javascript|application\/javascript|image\/svg\+xml)/i;
  const SVG_FILE_PROTO_RE = /(?:^|[\s"'(=:,])file\s*:/i;
  const SVG_CSS_IMPORT_RE = /@import\b/i;
  const SVG_CSS_URL_CALL_RE = /url\s*\(([^)]*)\)/gi;
  const SVG_CSS_UNCLOSED_URL_RE = /url\s*\([^)]*$/i;
  const SVG_LOCAL_FRAGMENT_RE = /^#[A-Za-z0-9_.:-]+$/;
  const SVG_HREF_ATTR_RE =
    /(?:^|[\s"'/])(?:(?:xlink\s*:\s*)?href|src)\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+))/gi;
  const SVG_SAFE_XMLNS_ATTR_RE =
    /\bxmlns(?::(?:svg|xlink|xml))?\s*=\s*(?:"(?:http:\/\/www\.w3\.org\/2000\/svg|http:\/\/www\.w3\.org\/1999\/xlink|http:\/\/www\.w3\.org\/XML\/1998\/namespace)"|'(?:http:\/\/www\.w3\.org\/2000\/svg|http:\/\/www\.w3\.org\/1999\/xlink|http:\/\/www\.w3\.org\/XML\/1998\/namespace)')/gi;
  const SVG_HTTP_URL_RE = /https?:\/\//i;
  const SVG_PROTOCOL_RELATIVE_RE = /(?:^|[\s"'(=:,])\/\/[^\s"'<>)]+/i;

  const DATA_IMAGE_URI_RE =
    /^data:image\/(png|jpeg|jpg|webp|gif|x-icon|vnd\.microsoft\.icon|svg\+xml)((?:;[a-z0-9.+-]+(?:=[a-z0-9.+-]+)?)*),([\s\S]*)$/i;
  const STRICT_BASE64_RE = /^[A-Za-z0-9+/]*={0,2}$/;

  const CONTROL_CHARS_RE = /[\u0000-\u0008\u000b\u000c\u000e-\u001f\u007f]/g;

  /** 解码十进制与十六进制 XML/HTML 字符实体及常见危险命名实体，防止实体编码绕过安全检查 */
  function decodeNumericEntities(input: string): string {
    return input
      .replace(/&#x([0-9a-fA-F]+);?/g, (_match, hex: string) => {
        const code = Number.parseInt(hex, 16);
        if (!Number.isFinite(code) || code <= 0 || code > 0x10ffff) {
          return '';
        }
        try {
          return String.fromCodePoint(code);
        } catch {
          return '';
        }
      })
      .replace(/&#([0-9]+);?/g, (_match, dec: string) => {
        const code = Number.parseInt(dec, 10);
        if (!Number.isFinite(code) || code <= 0 || code > 0x10ffff) {
          return '';
        }
        try {
          return String.fromCodePoint(code);
        } catch {
          return '';
        }
      })
      .replace(/&(colon|tab|newline|sol);/gi, (_match, name: string) => {
        switch (name.toLowerCase()) {
          case 'colon':
            return ':';
          case 'tab':
            return '\t';
          case 'newline':
            return '\n';
          case 'sol':
            return '/';
          default:
            return '';
        }
      });
  }

  /** 解码 CSS 反斜杠十六进制转义，防止 `@\69mport` 或 `\75rl(...)` 绕过审计 */
  function decodeCssEscapes(input: string): string {
    return input
      .replace(/\\([0-9a-fA-F]{1,6})[ \t\r\n\f]?/g, (_match, hex: string) => {
        const code = Number.parseInt(hex, 16);
        if (!Number.isFinite(code) || code <= 0 || code > 0x10ffff) {
          return '';
        }
        try {
          return String.fromCodePoint(code);
        } catch {
          return '';
        }
      })
      .replace(/\\([^\r\n\f0-9a-fA-F])/g, '$1');
  }

  /** 剥离 CSS url(...) 参数外围引号（支持单/双引号及 XML 属性实体引号） */
  function stripCssUrlQuotes(rawValue: string): string {
    const trimmed = rawValue.trim();
    if (trimmed.startsWith('"') && trimmed.endsWith('"') && trimmed.length >= 2) {
      return trimmed.slice(1, -1).trim();
    }
    if (trimmed.startsWith("'") && trimmed.endsWith("'") && trimmed.length >= 2) {
      return trimmed.slice(1, -1).trim();
    }
    if (trimmed.startsWith('&quot;') && trimmed.endsWith('&quot;') && trimmed.length >= 12) {
      return trimmed.slice(6, -6).trim();
    }
    if (trimmed.startsWith('&apos;') && trimmed.endsWith('&apos;') && trimmed.length >= 12) {
      return trimmed.slice(6, -6).trim();
    }
    return trimmed;
  }

  /** 将 Base64 字符串解码为原始字节数组 */
  function decodeBase64ToBytes(rawBase64: string): Uint8Array | null {
    const compact = rawBase64.replace(/\s+/g, '');
    if (compact.length === 0) {
      return new Uint8Array(0);
    }
    if (compact.length % 4 !== 0 || !STRICT_BASE64_RE.test(compact)) {
      return null;
    }
    if (typeof atob !== 'function') {
      return null;
    }
    try {
      const binary = atob(compact);
      const bytes = new Uint8Array(binary.length);
      for (let i = 0; i < binary.length; i += 1) {
        bytes[i] = binary.charCodeAt(i);
      }
      return bytes;
    } catch {
      return null;
    }
  }

  /** 将原始字节编码为 Base64 字符串（仅用于无挂载生命周期的 SSR 同步渲染兜底） */
  function encodeBytesToBase64(bytes: Uint8Array): string {
    if (typeof btoa !== 'function') {
      return '';
    }
    let binary = '';
    const chunkSize = 0x8000;
    for (let i = 0; i < bytes.length; i += chunkSize) {
      const chunk = bytes.subarray(i, Math.min(i + chunkSize, bytes.length));
      binary += String.fromCharCode(...chunk);
    }
    return btoa(binary);
  }

  /** 复制外部传入字节为独立不可变副本，杜绝审计后外部篡改（TOCTOU）并兼容 TS 5.7 BlobPart 类型 */
  function copyToStandaloneBytes(input: unknown): Uint8Array | null {
    if (input instanceof Uint8Array) {
      const copy = new Uint8Array(input.byteLength);
      copy.set(input);
      return copy;
    }
    if (input instanceof ArrayBuffer) {
      const copy = new Uint8Array(input.byteLength);
      copy.set(new Uint8Array(input));
      return copy;
    }
    return null;
  }

  /** 将 Uint8Array 转为独立 ArrayBuffer，严格匹配浏览器与 Node 的 Blob 构造参数 */
  function toStandaloneArrayBuffer(bytes: Uint8Array): ArrayBuffer {
    const copy = new Uint8Array(bytes.byteLength);
    copy.set(bytes);
    return copy.buffer;
  }

  /** 严格按 UTF-8 解码 SVG 字节（拒绝 NUL 字节与任意非法 UTF-8 字节序列） */
  function decodeStrictUtf8SvgBytes(bytes: Uint8Array): string | null {
    for (let i = 0; i < bytes.length; i += 1) {
      if (bytes[i] === 0) {
        return null;
      }
    }
    const withoutBom =
      bytes.length >= 3 &&
      bytes[0] === 0xef &&
      bytes[1] === 0xbb &&
      bytes[2] === 0xbf
        ? bytes.subarray(3)
        : bytes;
    if (typeof TextDecoder === 'undefined') {
      return null;
    }
    try {
      return new TextDecoder('utf-8', { fatal: true }).decode(withoutBom);
    } catch {
      return null;
    }
  }

  /** 归一化图片格式名称（jpg 与 jpeg 视作同格式） */
  function normalizeImageFormat(format: string): string {
    const lower = format.trim().toLowerCase();
    return lower === 'jpeg' ? 'jpg' : lower;
  }

  /** 根据支持的图片格式返回权威规范 MIME 类型 */
  function getCanonicalMimeForFormat(format: string): string | null {
    switch (normalizeImageFormat(format)) {
      case 'png':
        return 'image/png';
      case 'jpg':
        return 'image/jpeg';
      case 'svg':
        return 'image/svg+xml';
      case 'webp':
        return 'image/webp';
      case 'gif':
        return 'image/gif';
      case 'ico':
        return 'image/x-icon';
      default:
        return null;
    }
  }

  /** 从规范 MIME 推导对应图片格式 */
  function inferFormatFromMime(mime: string): string | null {
    switch (mime.trim().toLowerCase()) {
      case 'image/png':
        return 'png';
      case 'image/jpeg':
      case 'image/jpg':
        return 'jpg';
      case 'image/svg+xml':
        return 'svg';
      case 'image/webp':
        return 'webp';
      case 'image/gif':
        return 'gif';
      case 'image/x-icon':
      case 'image/vnd.microsoft.icon':
        return 'ico';
      default:
        return null;
    }
  }

  /** 校验位图原始字节是否具备与声明格式匹配的真实文件头魔数（与 Rust has_image_magic 对齐） */
  function hasExpectedRasterMagic(bytes: Uint8Array, format: string): boolean {
    switch (normalizeImageFormat(format)) {
      case 'png':
        return (
          bytes.length >= 8 &&
          bytes[0] === 0x89 &&
          bytes[1] === 0x50 &&
          bytes[2] === 0x4e &&
          bytes[3] === 0x47 &&
          bytes[4] === 0x0d &&
          bytes[5] === 0x0a &&
          bytes[6] === 0x1a &&
          bytes[7] === 0x0a
        );
      case 'jpg':
        return (
          bytes.length >= 3 &&
          bytes[0] === 0xff &&
          bytes[1] === 0xd8 &&
          bytes[2] === 0xff
        );
      case 'gif':
        return (
          bytes.length >= 6 &&
          bytes[0] === 0x47 &&
          bytes[1] === 0x49 &&
          bytes[2] === 0x46 &&
          bytes[3] === 0x38 &&
          (bytes[4] === 0x37 || bytes[4] === 0x39) &&
          bytes[5] === 0x61
        );
      case 'webp':
        return (
          bytes.length >= 12 &&
          bytes[0] === 0x52 &&
          bytes[1] === 0x49 &&
          bytes[2] === 0x46 &&
          bytes[3] === 0x46 &&
          bytes[8] === 0x57 &&
          bytes[9] === 0x45 &&
          bytes[10] === 0x42 &&
          bytes[11] === 0x50
        );
      case 'ico':
        return (
          bytes.length >= 6 &&
          bytes[0] === 0x00 &&
          bytes[1] === 0x00 &&
          bytes[2] === 0x01 &&
          bytes[3] === 0x00
        );
      default:
        return false;
    }
  }

  /** 校验图片格式是否位于允许的六类支持清单中 */
  export function isSupportedImageFormat(format: string): boolean {
    if (typeof format !== 'string') {
      return false;
    }
    const normalized = format.trim().toLowerCase();
    return SUPPORTED_IMAGE_FORMAT_SET.has(normalized);
  }

  /**
   * 严格校验 SVG 原始文本是否安全（零脚本、零事件处理器、零 DTD 实体、零外链/相对资源）：
   * - 拦截脚本标签、内联 on* 事件、危险协议、foreignObject/嵌入容器/xml-stylesheet；
   * - 拦截全部非同文档 `#fragment` 的 href / xlink:href / src（含 `<use>` 外链）；
   * - 拦截 CSS `@import` 以及全部指向外部或相对资源的 `url(...)`（仅放行纯 `#fragment` 引用）；
   * - 仅放行精确 W3C SVG/XLink/XML 命名空间声明。
   */
  export function sanitizeOrValidateSvgPayload(rawSvg: string): SvgSecurityValidationResult {
    const violations: string[] = [];
    const addViolation = (code: string): void => {
      if (!violations.includes(code)) {
        violations.push(code);
      }
    };

    if (typeof rawSvg !== 'string' || rawSvg.trim().length === 0) {
      return {
        safe: false,
        reason: 'SVG 内容为空，已拦截渲染',
        violations: ['empty_svg_payload'],
      };
    }

    const normalizedRaw = rawSvg.replace(CONTROL_CHARS_RE, '');
    const decodedEntities = decodeNumericEntities(normalizedRaw).replace(CONTROL_CHARS_RE, '');
    const decodedCss = decodeCssEscapes(decodedEntities).replace(CONTROL_CHARS_RE, '');
    const inspectionVariants: string[] = [normalizedRaw];
    if (decodedEntities !== normalizedRaw) {
      inspectionVariants.push(decodedEntities);
    }
    if (decodedCss !== decodedEntities && decodedCss !== normalizedRaw) {
      inspectionVariants.push(decodedCss);
    }

    if (!SVG_OPEN_TAG_RE.test(normalizedRaw)) {
      addViolation('invalid_svg_root');
    }

    for (const candidate of inspectionVariants) {
      if (SVG_SCRIPT_TAG_RE.test(candidate)) {
        addViolation('forbidden_script_tag');
      }
      if (SVG_EVENT_HANDLER_RE.test(candidate)) {
        addViolation('forbidden_event_handler');
      }
      if (SVG_DANGEROUS_ANIMATE_ATTR_RE.test(candidate)) {
        addViolation('forbidden_animation_attribute');
      }
      if (SVG_JAVASCRIPT_PROTO_RE.test(candidate)) {
        addViolation('forbidden_javascript_protocol');
      }
      if (SVG_VBSCRIPT_PROTO_RE.test(candidate)) {
        addViolation('forbidden_vbscript_protocol');
      }
      if (SVG_DATA_HTML_RE.test(candidate)) {
        addViolation('forbidden_data_html');
      }
      if (SVG_FILE_PROTO_RE.test(candidate)) {
        addViolation('forbidden_file_protocol');
      }
      if (SVG_FOREIGN_OBJECT_RE.test(candidate)) {
        addViolation('forbidden_foreign_object');
      }
      if (SVG_DTD_ENTITY_RE.test(candidate)) {
        addViolation('forbidden_dtd_entity');
      }
      if (SVG_XML_STYLESHEET_RE.test(candidate)) {
        addViolation('forbidden_xml_stylesheet');
      }
      if (SVG_IFRAME_TAG_RE.test(candidate)) {
        addViolation('forbidden_iframe_tag');
      }
      if (SVG_OBJECT_TAG_RE.test(candidate)) {
        addViolation('forbidden_object_tag');
      }
      if (SVG_EMBED_TAG_RE.test(candidate)) {
        addViolation('forbidden_embed_tag');
      }
      if (SVG_HTML_EMBED_TAG_RE.test(candidate)) {
        addViolation('forbidden_html_embed_tag');
      }

      const withoutCssComments = candidate.replace(/\/\*[\s\S]*?\*\//g, '');
      if (SVG_CSS_IMPORT_RE.test(withoutCssComments)) {
        addViolation('forbidden_css_import');
      }
      if (SVG_CSS_UNCLOSED_URL_RE.test(withoutCssComments)) {
        addViolation('forbidden_css_external_url');
      }

      // 校验所有 CSS url(...) 仅允许纯同文档 `#fragment` 引用，拒绝外部与相对外链资源
      SVG_CSS_URL_CALL_RE.lastIndex = 0;
      let urlMatch = SVG_CSS_URL_CALL_RE.exec(withoutCssComments);
      while (urlMatch !== null) {
        const inner = stripCssUrlQuotes(urlMatch[1] ?? '');
        if (!SVG_LOCAL_FRAGMENT_RE.test(inner)) {
          addViolation('forbidden_css_external_url');
          if (SVG_JAVASCRIPT_PROTO_RE.test(inner)) {
            addViolation('forbidden_javascript_protocol');
          }
          if (SVG_VBSCRIPT_PROTO_RE.test(inner)) {
            addViolation('forbidden_vbscript_protocol');
          }
          if (SVG_DATA_HTML_RE.test(inner)) {
            addViolation('forbidden_data_html');
          }
        }
        urlMatch = SVG_CSS_URL_CALL_RE.exec(withoutCssComments);
      }

      // 校验所有 href / xlink:href / src（含 `<use>`）仅允许纯同文档 `#fragment` 引用，拒绝一切外链与脚本协议
      SVG_HREF_ATTR_RE.lastIndex = 0;
      let hrefMatch = SVG_HREF_ATTR_RE.exec(candidate);
      while (hrefMatch !== null) {
        const rawTarget = (hrefMatch[1] ?? hrefMatch[2] ?? hrefMatch[3] ?? '').trim();
        const compactTarget = rawTarget.replace(/\s+/g, '');
        if (compactTarget.length > 0 && !SVG_LOCAL_FRAGMENT_RE.test(compactTarget)) {
          addViolation('forbidden_external_href');
          if (SVG_JAVASCRIPT_PROTO_RE.test(compactTarget)) {
            addViolation('forbidden_javascript_protocol');
          }
          if (SVG_VBSCRIPT_PROTO_RE.test(compactTarget)) {
            addViolation('forbidden_vbscript_protocol');
          }
          if (SVG_DATA_HTML_RE.test(compactTarget)) {
            addViolation('forbidden_data_html');
          }
        }
        hrefMatch = SVG_HREF_ATTR_RE.exec(candidate);
      }

      // 仅剥离精确白名单 W3C 命名空间属性后再扫描外部 http(s):// 与协议相对 // 链接
      const withoutSafeXmlns = candidate.replace(SVG_SAFE_XMLNS_ATTR_RE, ' ');
      if (SVG_HTTP_URL_RE.test(withoutSafeXmlns)) {
        addViolation('forbidden_http_url');
      }
      if (SVG_PROTOCOL_RELATIVE_RE.test(withoutSafeXmlns)) {
        addViolation('forbidden_protocol_relative_url');
      }
    }

    if (violations.length === 0) {
      return {
        safe: true,
        reason: null,
        violations: [],
      };
    }

    return {
      safe: false,
      reason: `SVG 包含受禁脚本、实体或外部资源引用（${violations.join(', ')}），已安全拦截预览`,
      violations,
    };
  }

  /** 将声明的图片格式与 image/<mime> 归一化比对，防止跨格式伪装绕过审计 */
  function isMimeCompatibleWithFormat(mimeSubtype: string, format: string): boolean {
    const normMime = mimeSubtype.toLowerCase();
    const normFmt = normalizeImageFormat(format);
    switch (normFmt) {
      case 'png':
        return normMime === 'png';
      case 'jpg':
        return normMime === 'jpeg' || normMime === 'jpg';
      case 'webp':
        return normMime === 'webp';
      case 'gif':
        return normMime === 'gif';
      case 'ico':
        return normMime === 'x-icon' || normMime === 'vnd.microsoft.icon';
      case 'svg':
        return normMime === 'svg+xml';
      default:
        return false;
    }
  }

  /** 从 contentType/mimeType 中提取规范 MIME 主体（剥离 `; charset=...` 参数） */
  function extractMimeEssence(rawMime: string | undefined): string | null {
    if (typeof rawMime !== 'string') {
      return null;
    }
    const essence = rawMime.split(';')[0]?.trim().toLowerCase() ?? '';
    return essence.length > 0 ? essence : null;
  }

  /**
   * 对实际拉取到的二进制图片载荷执行完整安全与格式审计：
   * - 校验非空字节并生成独立防篡改副本；
   * - 校验 mimeType/contentType 与声明格式一致（防跨格式 MIME 伪装）；
   * - 校验可选 metadata 与请求上下文一致；
   * - SVG 执行严格 UTF-8 解码与全量安全审计；位图校验真实魔数。
   */
  export function auditImagePreviewPayload(
    payload: ResolvePreviewResult,
    expectedFormat: string,
    expectedCtx?: Partial<ImagePreviewRequestContext>,
  ): ImagePreviewAuditResult {
    if (!isSupportedImageFormat(expectedFormat)) {
      return {
        safe: false,
        failureKind: 'error',
        reason: `不支持的图片格式 "${expectedFormat}"`,
        violations: ['unsupported_image_format'],
        canonicalMime: null,
        sanitizedBytes: null,
      };
    }

    const canonicalMime = getCanonicalMimeForFormat(expectedFormat);
    if (canonicalMime === null) {
      return {
        safe: false,
        failureKind: 'error',
        reason: `无法解析图片格式 "${expectedFormat}" 对应的安全 MIME 类型`,
        violations: ['unsupported_image_format'],
        canonicalMime: null,
        sanitizedBytes: null,
      };
    }

    const copiedBytes = copyToStandaloneBytes(payload.bytes);
    if (copiedBytes === null) {
      return {
        safe: false,
        failureKind: 'blocked',
        reason: '图片预览载荷缺少有效的原始二进制字节（Uint8Array / ArrayBuffer），已拒绝渲染',
        violations: ['missing_preview_bytes'],
        canonicalMime: null,
        sanitizedBytes: null,
      };
    }

    if (copiedBytes.byteLength === 0) {
      return {
        safe: false,
        failureKind: 'error',
        reason: '图片原始字节为空，已禁用预览',
        violations: ['empty_preview_bytes'],
        canonicalMime: null,
        sanitizedBytes: null,
      };
    }

    const declaredMime = extractMimeEssence(payload.mimeType ?? payload.contentType);
    if (declaredMime !== null) {
      if (!declaredMime.startsWith('image/')) {
        return {
          safe: false,
          failureKind: 'blocked',
          reason: `禁止加载非图片 MIME（${declaredMime}）的预览载荷`,
          violations: ['unsafe_mime_type'],
          canonicalMime: null,
          sanitizedBytes: null,
        };
      }
      const subtype = declaredMime.slice('image/'.length);
      if (!isMimeCompatibleWithFormat(subtype, expectedFormat)) {
        return {
          safe: false,
          failureKind: 'blocked',
          reason: `图片数据 MIME（${declaredMime}）与声明格式（${expectedFormat}）不匹配，已拦截渲染`,
          violations: ['mime_format_mismatch'],
          canonicalMime: null,
          sanitizedBytes: null,
        };
      }
    }

    // 若载荷附带元数据，强制校验其与当前请求上下文和字节长度一致
    const meta = payload.metadata;
    if (meta !== undefined) {
      if (
        (expectedCtx?.repoId !== undefined &&
          meta.repoId !== undefined &&
          meta.repoId !== expectedCtx.repoId) ||
        (expectedCtx?.basis !== undefined &&
          meta.basis !== undefined &&
          meta.basis !== expectedCtx.basis) ||
        (expectedCtx?.side !== undefined &&
          meta.side !== undefined &&
          meta.side !== expectedCtx.side) ||
        (expectedCtx?.fingerprint !== undefined &&
          meta.fingerprint !== undefined &&
          meta.fingerprint !== expectedCtx.fingerprint) ||
        (expectedCtx?.previewHandle !== undefined &&
          meta.previewHandle !== undefined &&
          meta.previewHandle !== expectedCtx.previewHandle) ||
        (meta.format !== undefined &&
          normalizeImageFormat(meta.format) !== normalizeImageFormat(expectedFormat))
      ) {
        return {
          safe: false,
          failureKind: 'blocked',
          reason: '图片预览响应元数据与当前请求上下文不一致，已拦截渲染',
          violations: ['metadata_context_mismatch'],
          canonicalMime: null,
          sanitizedBytes: null,
        };
      }

      if (meta.byteSize !== undefined && meta.byteSize !== copiedBytes.byteLength) {
        return {
          safe: false,
          failureKind: 'error',
          reason: `图片实际字节长度（${copiedBytes.byteLength}）与声明体积（${meta.byteSize}）不一致，已禁用预览`,
          violations: ['byte_size_mismatch'],
          canonicalMime: null,
          sanitizedBytes: null,
        };
      }
    }

    if (normalizeImageFormat(expectedFormat) === 'svg') {
      const decodedSvg = decodeStrictUtf8SvgBytes(copiedBytes);
      if (decodedSvg === null) {
        return {
          safe: false,
          failureKind: 'blocked',
          reason: 'SVG 原始字节包含非法 UTF-8 编码或 NUL 字节，已安全拦截预览',
          violations: ['invalid_utf8_svg'],
          canonicalMime: null,
          sanitizedBytes: null,
        };
      }

      const svgCheck = sanitizeOrValidateSvgPayload(decodedSvg);
      if (!svgCheck.safe) {
        return {
          safe: false,
          failureKind: 'blocked',
          reason: svgCheck.reason ?? 'SVG 包含不安全内容，已拦截预览',
          violations: svgCheck.violations,
          canonicalMime: null,
          sanitizedBytes: null,
        };
      }

      return {
        safe: true,
        failureKind: null,
        reason: null,
        violations: [],
        canonicalMime,
        sanitizedBytes: copiedBytes,
      };
    }

    if (!hasExpectedRasterMagic(copiedBytes, expectedFormat)) {
      return {
        safe: false,
        failureKind: 'error',
        reason: `图片原始字节与声明格式（${expectedFormat}）魔数不匹配或文件头已损坏，已禁用预览`,
        violations: ['invalid_image_magic'],
        canonicalMime: null,
        sanitizedBytes: null,
      };
    }

    return {
      safe: true,
      failureKind: null,
      reason: null,
      violations: [],
      canonicalMime,
      sanitizedBytes: copiedBytes,
    };
  }

  /** 将合法 data:image/* URI 解码为实际字节与 MIME；严禁放行裸 blob: 或外部协议 */
  function decodeSafeDataImageUriToPayload(
    src: string,
    format?: string,
  ):
    | { ok: true; payload: ResolvePreviewResult; inferredFormat: string }
    | { ok: false; failureKind: 'blocked' | 'error'; reason: string; violations: string[] } {
    if (typeof src !== 'string') {
      return {
        ok: false,
        failureKind: 'blocked',
        reason: '图片预览来源无效',
        violations: ['unsafe_preview_source'],
      };
    }
    const trimmed = src.trim();
    if (trimmed.length === 0) {
      return {
        ok: false,
        failureKind: 'blocked',
        reason: '图片预览来源为空',
        violations: ['unsafe_preview_source'],
      };
    }

    if (format !== undefined && format.trim().length > 0 && !isSupportedImageFormat(format)) {
      return {
        ok: false,
        failureKind: 'error',
        reason: `不支持的图片格式 "${format}"`,
        violations: ['unsupported_image_format'],
      };
    }

    const lower = trimmed.toLowerCase();
    if (lower.startsWith('blob:')) {
      return {
        ok: false,
        failureKind: 'blocked',
        reason: '禁止直接放行未经实际字节审计的 blob: 预览地址，请提供原始字节由组件审计后创建 Object URL',
        violations: ['unverified_blob_url'],
      };
    }
    if (lower.startsWith('http://') || lower.startsWith('https://')) {
      return {
        ok: false,
        failureKind: 'blocked',
        reason: '禁止通过外部 HTTP(S) 地址加载图片预览',
        violations: ['unsafe_preview_source'],
      };
    }
    if (lower.startsWith('//')) {
      return {
        ok: false,
        failureKind: 'blocked',
        reason: '禁止通过协议相对外链（//）加载图片预览',
        violations: ['unsafe_preview_source'],
      };
    }
    if (lower.startsWith('javascript:') || lower.startsWith('vbscript:')) {
      return {
        ok: false,
        failureKind: 'blocked',
        reason: '禁止通过脚本协议加载图片预览',
        violations: ['unsafe_preview_source'],
      };
    }
    if (lower.startsWith('file:')) {
      return {
        ok: false,
        failureKind: 'blocked',
        reason: '禁止通过 file:// 协议直接访问本地路径',
        violations: ['unsafe_preview_source'],
      };
    }
    if (lower.startsWith('data:text/html')) {
      return {
        ok: false,
        failureKind: 'blocked',
        reason: '禁止加载 data:text/html 载荷',
        violations: ['unsafe_preview_source'],
      };
    }

    if (!lower.startsWith('data:')) {
      return {
        ok: false,
        failureKind: 'blocked',
        reason: '仅允许经过字节审计的原始二进制载荷或安全 data:image/* 预览来源',
        violations: ['unsafe_preview_source'],
      };
    }

    const match = DATA_IMAGE_URI_RE.exec(trimmed);
    if (!match) {
      return {
        ok: false,
        failureKind: 'blocked',
        reason: '仅允许安全白名单图片 MIME 的 data:image/* 预览来源',
        violations: ['unsafe_preview_source'],
      };
    }

    const mimeSubtype = match[1].toLowerCase();
    const rawParams = match[2] ?? '';
    const rawPayload = match[3] ?? '';
    const mimeType = `image/${mimeSubtype}`;
    const inferredFormat = inferFormatFromMime(mimeType);
    if (inferredFormat === null) {
      return {
        ok: false,
        failureKind: 'blocked',
        reason: '不支持的 data:image MIME 类型',
        violations: ['unsafe_mime_type'],
      };
    }

    if (
      format !== undefined &&
      format.trim().length > 0 &&
      !isMimeCompatibleWithFormat(mimeSubtype, format)
    ) {
      return {
        ok: false,
        failureKind: 'blocked',
        reason: `图片数据 MIME（${mimeType}）与声明格式（${format}）不匹配`,
        violations: ['mime_format_mismatch'],
      };
    }

    const paramTokens = rawParams
      .split(';')
      .map((token) => token.trim().toLowerCase())
      .filter((token) => token.length > 0);
    const isBase64 = paramTokens.includes('base64');

    let bytes: Uint8Array | null = null;
    if (isBase64) {
      bytes = decodeBase64ToBytes(rawPayload);
      if (bytes === null) {
        return {
          ok: false,
          failureKind: mimeSubtype === 'svg+xml' ? 'blocked' : 'error',
          reason:
            mimeSubtype === 'svg+xml'
              ? 'SVG Base64 数据格式损坏，已拦截预览'
              : '图片 Base64 数据格式损坏，已禁用预览',
          violations: ['invalid_base64_payload'],
        };
      }
    } else if (mimeSubtype === 'svg+xml') {
      try {
        const escapedLonePercents = rawPayload.replace(/%(?![0-9a-fA-F]{2})/g, '%25');
        const decodedText = decodeURIComponent(escapedLonePercents);
        bytes = new TextEncoder().encode(decodedText);
      } catch {
        return {
          ok: false,
          failureKind: 'blocked',
          reason: 'SVG URI 编码损坏，已拦截预览',
          violations: ['invalid_svg_uri_encoding'],
        };
      }
    } else {
      return {
        ok: false,
        failureKind: 'error',
        reason: '非 SVG 的 data:image/* 必须采用 Base64 编码以校验原始字节',
        violations: ['invalid_image_encoding'],
      };
    }

    return {
      ok: true,
      payload: { bytes, mimeType },
      inferredFormat,
    };
  }

  /**
   * 严格校验单侧图片预览来源字符串是否安全：
   * - 严禁直接放行未经实际字节审计的裸 `blob:` URL；
   * - 显式拒绝 `http(s)://`、`//`、`javascript:`、`vbscript:`、`file:`、`data:text/html`；
   * - 白名单 `data:image/*` 均解码为实际字节并执行完整的魔数/严格 UTF-8 + SVG 安全审计。
   */
  export function isSafeImagePreviewSource(
    src: string,
    format?: string,
  ): { safe: boolean; reason: string | null } {
    const decoded = decodeSafeDataImageUriToPayload(src, format);
    if (!decoded.ok) {
      return { safe: false, reason: decoded.reason };
    }
    const targetFormat =
      format !== undefined && format.trim().length > 0 ? format : decoded.inferredFormat;
    const audit = auditImagePreviewPayload(decoded.payload, targetFormat);
    return { safe: audit.safe, reason: audit.reason };
  }

  /** 计算图片新旧字节体积增减与百分比变化文案 */
  export function formatImageByteDelta(
    oldBytes: number | null,
    newBytes: number | null,
  ): { delta: number | null; percent: number | null; text: string } {
    const safeOld =
      typeof oldBytes === 'number' && Number.isFinite(oldBytes) && oldBytes >= 0
        ? oldBytes
        : null;
    const safeNew =
      typeof newBytes === 'number' && Number.isFinite(newBytes) && newBytes >= 0
        ? newBytes
        : null;

    if (safeOld === null && safeNew === null) {
      return { delta: null, percent: null, text: '无体积信息' };
    }
    if (safeOld === null && safeNew !== null) {
      return {
        delta: safeNew,
        percent: null,
        text: `+${formatByteSize(safeNew)}（新增）`,
      };
    }
    if (safeOld !== null && safeNew === null) {
      return {
        delta: -safeOld,
        percent: null,
        text: `-${formatByteSize(safeOld)}（已删除）`,
      };
    }

    if (safeOld === null || safeNew === null) {
      return { delta: null, percent: null, text: '无体积信息' };
    }

    const delta = safeNew - safeOld;

    if (delta === 0) {
      return {
        delta: 0,
        percent: 0,
        text: '0 B (0.0%)',
      };
    }

    const sign = delta > 0 ? '+' : '-';
    const absText = formatByteSize(Math.abs(delta));
    if (safeOld === 0) {
      return {
        delta,
        percent: null,
        text: `${sign}${absText}（旧版本为空）`,
      };
    }

    const percent = (delta / safeOld) * 100;
    const percentSign = percent > 0 ? '+' : '-';
    return {
      delta,
      percent,
      text: `${sign}${absText} (${percentSign}${Math.abs(percent).toFixed(1)}%)`,
    };
  }

  /** 计算图片新旧对比的变更类型、尺寸变化与体积变化摘要 */
  export function computeImageDeltaSummary(
    imageDiff: ImageDiffMetadata | null,
  ): ImageDeltaSummary {
    const oldSide = imageDiff?.oldSide ?? null;
    const newSide = imageDiff?.newSide ?? null;

    if (oldSide === null && newSide === null) {
      return {
        changeKind: 'empty',
        byteDelta: null,
        byteDeltaPercent: null,
        byteDeltaText: '无体积信息',
        dimensionChangeText: '无尺寸信息',
      };
    }

    const byteInfo = formatImageByteDelta(
      oldSide?.byteSize ?? null,
      newSide?.byteSize ?? null,
    );

    if (oldSide === null && newSide !== null) {
      const dimText =
        newSide.width > 0 && newSide.height > 0
          ? `新增 ${newSide.width} × ${newSide.height}`
          : '新增（尺寸未知）';
      return {
        changeKind: 'added',
        byteDelta: byteInfo.delta,
        byteDeltaPercent: byteInfo.percent,
        byteDeltaText: byteInfo.text,
        dimensionChangeText: dimText,
      };
    }

    if (oldSide !== null && newSide === null) {
      const dimText =
        oldSide.width > 0 && oldSide.height > 0
          ? `已删除（原 ${oldSide.width} × ${oldSide.height}）`
          : '已删除（原尺寸未知）';
      return {
        changeKind: 'deleted',
        byteDelta: byteInfo.delta,
        byteDeltaPercent: byteInfo.percent,
        byteDeltaText: byteInfo.text,
        dimensionChangeText: dimText,
      };
    }

    if (oldSide === null || newSide === null) {
      return {
        changeKind: 'empty',
        byteDelta: null,
        byteDeltaPercent: null,
        byteDeltaText: '无体积信息',
        dimensionChangeText: '无尺寸信息',
      };
    }

    const oldHasDims = oldSide.width > 0 && oldSide.height > 0;
    const newHasDims = newSide.width > 0 && newSide.height > 0;

    let dimensionChangeText: string;
    if (!oldHasDims || !newHasDims) {
      const oldDim = oldHasDims ? `${oldSide.width} × ${oldSide.height}` : '尺寸未知';
      const newDim = newHasDims ? `${newSide.width} × ${newSide.height}` : '尺寸未知';
      dimensionChangeText = `${oldDim} → ${newDim}`;
    } else if (oldSide.width === newSide.width && oldSide.height === newSide.height) {
      dimensionChangeText = `${newSide.width} × ${newSide.height}（尺寸未变）`;
    } else {
      const dw = newSide.width - oldSide.width;
      const dh = newSide.height - oldSide.height;
      const dwStr = dw === 0 ? '±0' : `${dw > 0 ? '+' : ''}${dw}`;
      const dhStr = dh === 0 ? '±0' : `${dh > 0 ? '+' : ''}${dh}`;
      dimensionChangeText = `${oldSide.width} × ${oldSide.height} → ${newSide.width} × ${newSide.height} (${dwStr}, ${dhStr})`;
    }

    return {
      changeKind: 'modified',
      byteDelta: byteInfo.delta,
      byteDeltaPercent: byteInfo.percent,
      byteDeltaText: byteInfo.text,
      dimensionChangeText,
    };
  }

  /** 默认后端图片预览句柄释放器：经 action_dispatch 触发 media.release，非 Tauri 环境安全静默忽略 */
  export async function defaultReleaseImagePreview(
    previewHandle: string,
    ctx?: { repoId?: string },
  ): Promise<void> {
    if (typeof previewHandle !== 'string' || previewHandle.trim().length === 0) {
      return;
    }
    if (!isTauriRuntime() && getIpcTransportAdapter() === null) {
      return;
    }
    try {
      await invokeCommand(IPC_COMMANDS.ACTION_DISPATCH, {
        actionId: `media.release:${previewHandle}`,
        repoId: ctx?.repoId ?? null,
      });
    } catch {
      // 释放失败或非 Tauri 预览环境安全静默忽略，绝不阻断切换与卸载
    }
  }

  /** 默认 Object URL 创建器（仅基于已通过审计的实际字节构建 Blob URL） */
  function defaultCreateObjectUrl(blob: Blob): string {
    if (typeof URL === 'undefined' || typeof URL.createObjectURL !== 'function') {
      throw new Error('当前运行环境不支持 URL.createObjectURL');
    }
    return URL.createObjectURL(blob);
  }

  /** 默认 Object URL 回收器（仅在存在 URL.revokeObjectURL 的运行时回收 blob: URL） */
  function defaultRevokeObjectUrl(url: string): void {
    if (
      typeof URL !== 'undefined' &&
      typeof URL.revokeObjectURL === 'function' &&
      url.startsWith('blob:')
    ) {
      try {
        URL.revokeObjectURL(url);
      } catch {
        // 安全静默忽略无效 URL 回收异常
      }
    }
  }

  /** 格式化单侧图片元信息摘要行 */
  function formatSideMetaLine(side: ImageSideMetadata): string {
    const dimText =
      side.width > 0 && side.height > 0 ? `${side.width} × ${side.height}` : '尺寸未知';
    return `${side.format.toUpperCase()} · ${dimText} · ${formatByteSize(side.byteSize)}`;
  }

  /** 将 Git 权限位转为简明中文描述（用于混合改动头栏徽标） */
  function formatCompactModeLabel(mode: string | null): string {
    switch (mode) {
      case '100644':
        return '100644（普通文件）';
      case '100755':
        return '100755（可执行文件）';
      case '120000':
        return '120000（符号链接）';
      case '160000':
        return '160000（Git 子模块）';
      case null:
        return '无';
      default:
        return mode;
    }
  }

  /** 提取混合改动（图片同时伴随路径重命名或权限位变化）的头栏元信息 */
  function buildImageMixedHeaderMeta(diff: DiffResponse): ImageMixedHeaderMeta {
    const hasRename =
      diff.oldPath !== null &&
      diff.newPath !== null &&
      diff.oldPath.length > 0 &&
      diff.newPath.length > 0 &&
      diff.oldPath !== diff.newPath;
    const renameText = hasRename ? `${diff.oldPath} → ${diff.newPath}` : null;

    const hasModeChange =
      diff.oldMode !== null &&
      diff.newMode !== null &&
      diff.oldMode !== diff.newMode;
    const modeChangeText = hasModeChange
      ? `${formatCompactModeLabel(diff.oldMode)} → ${formatCompactModeLabel(diff.newMode)}`
      : null;

    return {
      hasRename,
      renameText,
      hasModeChange,
      modeChangeText,
    };
  }

  /** 从后端 contentText 诊断字符串中提取指定侧（old/new）的具体受控错误原因 */
  function extractSideDiagnosticMessage(
    diff: DiffResponse,
    side: 'old' | 'new',
    sideMeta: ImageSideMetadata,
  ): string {
    if (typeof diff.contentText === 'string' && diff.contentText.trim().length > 0) {
      const segments = diff.contentText
        .split(';')
        .map((part) => part.trim())
        .filter((part) => part.length > 0);
      const prefix = `${side}:`;
      const matched = segments.find((seg) => seg.toLowerCase().startsWith(prefix));
      if (matched !== undefined) {
        const detail = matched.slice(prefix.length).trim();
        if (detail.length > 0) {
          return detail;
        }
      }
      if (segments.length > 0) {
        return diff.contentText.trim();
      }
    }

    if (diff.summaryOnly || diff.truncatedReasons.includes('MaxBytes')) {
      return `图片体积（${formatByteSize(sideMeta.byteSize)}）或像素尺寸超出安全预览上限，已受控禁用预览。`;
    }
    if (sideMeta.width <= 0 || sideMeta.height <= 0) {
      return '图片头部已损坏或无法解析尺寸，已安全禁用预览，不伪造文本 Patch。';
    }
    return '图片预览句柄不可用（可能已损坏、超限或被安全策略拦截），已安全禁用预览。';
  }

  /**
   * 将任意输入（ResolvePreviewResult 或受限字符串）统一转为实际字节并执行完整审计：
   * - 严禁直接放行裸 blob: URL 或不带原始字节的对象；
   * - 所有合法输入必须产出经审计的不可变字节副本及规范 MIME，供组件创建受控 Blob Object URL。
   */
  function extractAndAuditPreviewInput(
    raw: unknown,
    expectedFormat: string,
    expectedCtx?: Partial<ImagePreviewRequestContext>,
  ): ImagePreviewAuditResult {
    if (typeof raw === 'string') {
      const decoded = decodeSafeDataImageUriToPayload(raw, expectedFormat);
      if (!decoded.ok) {
        return {
          safe: false,
          failureKind: decoded.failureKind,
          reason: decoded.reason,
          violations: decoded.violations,
          canonicalMime: null,
          sanitizedBytes: null,
        };
      }
      return auditImagePreviewPayload(decoded.payload, expectedFormat, expectedCtx);
    }

    if (raw !== null && typeof raw === 'object') {
      const candidate = raw as Record<string, unknown>;
      if ('bytes' in candidate && candidate.bytes !== undefined) {
        const mimeType =
          typeof candidate.mimeType === 'string' ? candidate.mimeType : undefined;
        const contentType =
          typeof candidate.contentType === 'string' ? candidate.contentType : undefined;
        const metadata =
          candidate.metadata !== null &&
          candidate.metadata !== undefined &&
          typeof candidate.metadata === 'object'
            ? (candidate.metadata as ImagePreviewPayloadMetadata)
            : undefined;

        return auditImagePreviewPayload(
          {
            bytes: candidate.bytes as Uint8Array | ArrayBuffer,
            mimeType,
            contentType,
            metadata,
          },
          expectedFormat,
          expectedCtx,
        );
      }

      // 显式拦截缺失原始字节的旧式 { src: 'blob:...' } 或外部链接对象，绝不放行未审计 blob: 字符串
      if (typeof candidate.src === 'string') {
        const trimmedSrc = candidate.src.trim().toLowerCase();
        if (trimmedSrc.startsWith('blob:')) {
          return {
            safe: false,
            failureKind: 'blocked',
            reason:
              '禁止直接放行未经实际字节审计的 blob: 预览地址，必须由 resolvePreview 提供原始二进制字节',
            violations: ['unverified_blob_url'],
            canonicalMime: null,
            sanitizedBytes: null,
          };
        }
        return extractAndAuditPreviewInput(candidate.src, expectedFormat, expectedCtx);
      }
    }

    return {
      safe: false,
      failureKind: 'blocked',
      reason: '图片预览载荷格式非法或缺少原始二进制字节，已拦截渲染',
      violations: ['missing_preview_bytes'],
      canonicalMime: null,
      sanitizedBytes: null,
    };
  }

  /** 按句柄 / 侧名 / 指纹顺序从外部 previewSources 字典查找同步预览输入 */
  function lookupProvidedPreviewSource(
    previewSources: Readonly<Record<string, ImagePreviewSourceInput>> | undefined,
    side: 'old' | 'new',
    sideMeta: ImageSideMetadata,
  ): ImagePreviewSourceInput | null {
    if (previewSources === undefined) {
      return null;
    }
    const candidateKeys: string[] = [];
    if (sideMeta.previewHandle !== null && sideMeta.previewHandle.length > 0) {
      candidateKeys.push(sideMeta.previewHandle);
    }
    candidateKeys.push(side);
    if (sideMeta.fingerprint.length > 0) {
      candidateKeys.push(sideMeta.fingerprint);
    }

    for (const key of candidateKeys) {
      if (Object.prototype.hasOwnProperty.call(previewSources, key)) {
        const found = previewSources[key];
        if (found !== undefined) {
          return found;
        }
      }
    }
    return null;
  }

  /** 生成单侧完整请求身份键，用于复用判定与过期检测 */
  function makeSideIdentityKey(ctx: ImagePreviewRequestContext): string {
    return [
      ctx.repoId,
      ctx.repoPath,
      ctx.basis,
      String(ctx.stateVersion),
      String(ctx.indexVersion),
      ctx.side,
      ctx.fingerprint,
      ctx.previewHandle,
      ctx.format.toLowerCase(),
    ].join('|');
  }

  /** 构造缺侧初始状态 */
  function makeMissingSideState(side: 'old' | 'new'): ImagePreviewSideState {
    return {
      side,
      status: 'missing',
      metadata: null,
      src: null,
      errorMessage: null,
      securityViolations: [],
      previewHandle: null,
      fingerprint: null,
    };
  }

  /** 同步计算单侧可立即可判定的状态（仅用于 SSR 渲染首帧，所有输入同样强制通过字节级审计） */
  function evaluateSideSynchronously(
    side: 'old' | 'new',
    sideMeta: ImageSideMetadata | null,
    diff: DiffResponse,
    previewSources?: Readonly<Record<string, ImagePreviewSourceInput>>,
  ): ImagePreviewSideState {
    if (sideMeta === null) {
      return makeMissingSideState(side);
    }

    if (!isSupportedImageFormat(sideMeta.format)) {
      return {
        side,
        status: 'error',
        metadata: sideMeta,
        src: null,
        errorMessage: `不支持的图片预览格式：${sideMeta.format}`,
        securityViolations: [],
        previewHandle: sideMeta.previewHandle,
        fingerprint: sideMeta.fingerprint,
      };
    }

    if (sideMeta.previewHandle === null || sideMeta.previewHandle.trim().length === 0) {
      return {
        side,
        status: 'error',
        metadata: sideMeta,
        src: null,
        errorMessage: extractSideDiagnosticMessage(diff, side, sideMeta),
        securityViolations: [],
        previewHandle: null,
        fingerprint: sideMeta.fingerprint,
      };
    }

    const provided = lookupProvidedPreviewSource(previewSources, side, sideMeta);
    if (provided !== null) {
      const reqCtx: ImagePreviewRequestContext = {
        repoId: diff.repoId,
        repoPath: diff.repoPath,
        basis: diff.basis,
        stateVersion: diff.stateVersion,
        indexVersion: diff.indexVersion,
        side,
        fingerprint: sideMeta.fingerprint,
        previewHandle: sideMeta.previewHandle,
        format: sideMeta.format,
      };
      const audit = extractAndAuditPreviewInput(provided, sideMeta.format, reqCtx);
      if (!audit.safe || audit.sanitizedBytes === null || audit.canonicalMime === null) {
        return {
          side,
          status: audit.failureKind ?? 'blocked',
          metadata: sideMeta,
          src: null,
          errorMessage: audit.reason,
          securityViolations: audit.violations,
          previewHandle: sideMeta.previewHandle,
          fingerprint: sideMeta.fingerprint,
        };
      }

      // 仅在无挂载生命周期的 SSR 回退态使用由审计字节重新编码的受控 data URI，客户端挂载后统一替换为 Blob Object URL
      const encoded = encodeBytesToBase64(audit.sanitizedBytes);
      return {
        side,
        status: 'ready',
        metadata: sideMeta,
        src: `data:${audit.canonicalMime};base64,${encoded}`,
        errorMessage: null,
        securityViolations: [],
        previewHandle: sideMeta.previewHandle,
        fingerprint: sideMeta.fingerprint,
      };
    }

    return {
      side,
      status: 'idle',
      metadata: sideMeta,
      src: null,
      errorMessage: null,
      securityViolations: [],
      previewHandle: sideMeta.previewHandle,
      fingerprint: sideMeta.fingerprint,
    };
  }

  /** 校验会话状态是否与当前 DiffResponse 完全对齐，避免切换瞬间闪现旧图 */
  function isSessionAlignedWithDiff(
    session: ImagePreviewSessionState,
    diff: DiffResponse,
  ): boolean {
    const ctx = session.activeContext;
    if (ctx === null) {
      return false;
    }
    const oldMeta = diff.imageDiff?.oldSide ?? null;
    const newMeta = diff.imageDiff?.newSide ?? null;
    return (
      ctx.repoId === diff.repoId &&
      ctx.repoPath === diff.repoPath &&
      ctx.basis === diff.basis &&
      ctx.stateVersion === diff.stateVersion &&
      ctx.indexVersion === diff.indexVersion &&
      ctx.sourceFingerprint === diff.sourceFingerprint &&
      session.oldSide.fingerprint === (oldMeta?.fingerprint ?? null) &&
      session.oldSide.previewHandle === (oldMeta?.previewHandle ?? null) &&
      session.newSide.fingerprint === (newMeta?.fingerprint ?? null) &&
      session.newSide.previewHandle === (newMeta?.previewHandle ?? null)
    );
  }

  interface TrackedHandleLease {
    side: 'old' | 'new';
    handle: string;
    repoId: string;
    fullKey: string;
    released: boolean;
  }

  interface TrackedObjectUrlEntry {
    url: string;
    fullKey: string;
    sourceRef: ImagePreviewSourceInput | null;
    revoked: boolean;
  }

  /**
   * 创建可独立单测的图片预览会话生命周期管理器：
   * - 严禁直接放行未经实际字节审计的裸 blob: URL；所有渲染给 `<img>` 的预览地址均由本管理器
   *   在完成字节级格式/SVG 安全审计后通过 `URL.createObjectURL(new Blob(...))` 统一签发；
   * - 切换文件、切换 Staged/Unstaged 基准、版本升版、解码失败或组件卸载时，立即释放旧 previewHandle 并 revokeObjectURL；
   * - 异步解析返回时严格校验 repoId / repoPath / basis / stateVersion / indexVersion / fingerprint / previewHandle，
   *   拒收一切迟到响应且不为其创建多余 Object URL。
   */
  export function createImagePreviewSessionManager(
    options: ImagePreviewSessionManagerOptions = {},
  ): ImagePreviewSessionManager {
    const resolvePreview = options.resolvePreview;
    const releasePreview: ImagePreviewReleaser =
      options.releasePreview ?? defaultReleaseImagePreview;
    const createObjectUrl = options.createObjectUrl ?? defaultCreateObjectUrl;
    const revokeObjectUrl = options.revokeObjectUrl ?? defaultRevokeObjectUrl;

    let activeContext: ImagePreviewSessionContext | null = null;
    let oldSide: ImagePreviewSideState = makeMissingSideState('old');
    let newSide: ImagePreviewSideState = makeMissingSideState('new');
    let generation = 0;
    let droppedStaleCount = 0;
    let lastDroppedReason: ImagePreviewStaleDropReason | null = null;
    let disposed = false;

    const activeLeases = new Map<'old' | 'new', TrackedHandleLease>();
    const activeObjectUrls = new Map<'old' | 'new', TrackedObjectUrlEntry>();
    const releasedHandles: string[] = [];
    const revokedObjectUrls: string[] = [];
    const listeners = new Set<(state: ImagePreviewSessionState) => void>();

    function snapshotState(): ImagePreviewSessionState {
      return {
        activeContext: activeContext ? { ...activeContext } : null,
        oldSide: {
          ...oldSide,
          securityViolations: [...oldSide.securityViolations],
        },
        newSide: {
          ...newSide,
          securityViolations: [...newSide.securityViolations],
        },
        generation,
        activeHandles: [...activeLeases.values()]
          .filter((lease) => !lease.released)
          .map((lease) => lease.handle),
        releasedHandles: [...releasedHandles],
        revokedObjectUrls: [...revokedObjectUrls],
        droppedStaleCount,
        lastDroppedReason,
        disposed,
      };
    }

    function emitChange(): void {
      const snap = snapshotState();
      for (const listener of listeners) {
        listener(snap);
      }
    }

    function safeRevokeUrl(url: string): void {
      if (url.length === 0) {
        return;
      }
      revokedObjectUrls.push(url);
      try {
        revokeObjectUrl(url);
      } catch {
        // 清理阶段安全忽略回收回调异常
      }
    }

    async function safeReleaseLease(lease: TrackedHandleLease): Promise<void> {
      if (lease.released) {
        return;
      }
      lease.released = true;
      releasedHandles.push(lease.handle);
      try {
        await releasePreview(lease.handle, { repoId: lease.repoId });
      } catch {
        // 释放失败不中断主清理流程
      }
    }

    function revokeSideObjectUrl(side: 'old' | 'new'): void {
      const existing = activeObjectUrls.get(side);
      if (existing !== undefined) {
        activeObjectUrls.delete(side);
        if (!existing.revoked) {
          existing.revoked = true;
          safeRevokeUrl(existing.url);
        }
      }
    }

    function releaseSideLease(side: 'old' | 'new'): Promise<void> {
      const existing = activeLeases.get(side);
      if (existing !== undefined) {
        activeLeases.delete(side);
        return safeReleaseLease(existing);
      }
      return Promise.resolve();
    }

    function setSideState(side: 'old' | 'new', next: ImagePreviewSideState): void {
      if (side === 'old') {
        oldSide = next;
      } else {
        newSide = next;
      }
    }

    function getSideState(side: 'old' | 'new'): ImagePreviewSideState {
      return side === 'old' ? oldSide : newSide;
    }

    /** 基于通过安全审计的原始字节签发受控 Object URL */
    function createAuditedBlobUrl(sanitizedBytes: Uint8Array, canonicalMime: string): string {
      const blob = new Blob([toStandaloneArrayBuffer(sanitizedBytes)], {
        type: canonicalMime,
      });
      const url = createObjectUrl(blob);
      if (typeof url !== 'string' || !url.trim().toLowerCase().startsWith('blob:')) {
        if (typeof url === 'string' && url.length > 0) {
          safeRevokeUrl(url);
        }
        throw new Error('URL.createObjectURL 返回了非法的预览地址');
      }
      return url;
    }

    /** 判定异步返回时是否已过期，并返回精准的失配原因 */
    function detectStaleReason(
      reqCtx: ImagePreviewRequestContext,
      capturedGeneration: number,
    ): ImagePreviewStaleDropReason | null {
      if (disposed) {
        return 'disposed';
      }
      if (activeContext === null) {
        return 'missing_session';
      }
      if (activeContext.repoId !== reqCtx.repoId) {
        return 'repo_mismatch';
      }
      if (activeContext.repoPath !== reqCtx.repoPath) {
        return 'path_mismatch';
      }
      if (activeContext.basis !== reqCtx.basis) {
        return 'basis_mismatch';
      }
      if (activeContext.stateVersion !== reqCtx.stateVersion) {
        return 'stale_state_version';
      }
      if (activeContext.indexVersion !== reqCtx.indexVersion) {
        return 'stale_index_version';
      }
      const currentSide = getSideState(reqCtx.side);
      if (currentSide.fingerprint !== reqCtx.fingerprint) {
        return 'fingerprint_mismatch';
      }
      if (currentSide.previewHandle !== reqCtx.previewHandle) {
        return 'handle_mismatch';
      }
      if (capturedGeneration !== generation) {
        return 'generation_mismatch';
      }
      return null;
    }

    async function releaseAll(): Promise<void> {
      generation += 1;
      activeContext = null;
      const releaseTasks: Promise<void>[] = [
        releaseSideLease('old'),
        releaseSideLease('new'),
      ];
      revokeSideObjectUrl('old');
      revokeSideObjectUrl('new');
      oldSide = makeMissingSideState('old');
      newSide = makeMissingSideState('new');
      emitChange();
      await Promise.allSettled(releaseTasks);
    }

    async function sync(
      diff: DiffResponse | null,
      previewSources?: Readonly<Record<string, ImagePreviewSourceInput>>,
    ): Promise<void> {
      if (disposed) {
        return;
      }

      if (diff === null || diff.kind !== 'Image') {
        await releaseAll();
        return;
      }

      const nextContext: ImagePreviewSessionContext = {
        repoId: diff.repoId,
        repoPath: diff.repoPath,
        basis: diff.basis,
        stateVersion: diff.stateVersion,
        indexVersion: diff.indexVersion,
        sourceFingerprint: diff.sourceFingerprint,
      };

      const contextChanged =
        activeContext === null ||
        activeContext.repoId !== nextContext.repoId ||
        activeContext.repoPath !== nextContext.repoPath ||
        activeContext.basis !== nextContext.basis ||
        activeContext.stateVersion !== nextContext.stateVersion ||
        activeContext.indexVersion !== nextContext.indexVersion ||
        activeContext.sourceFingerprint !== nextContext.sourceFingerprint;

      const sidesToSync: Array<{ side: 'old' | 'new'; meta: ImageSideMetadata | null }> = [
        { side: 'old', meta: diff.imageDiff?.oldSide ?? null },
        { side: 'new', meta: diff.imageDiff?.newSide ?? null },
      ];

      let anySideIdentityChanged = contextChanged;
      for (const item of sidesToSync) {
        const prevSide = getSideState(item.side);
        if (
          prevSide.fingerprint !== (item.meta?.fingerprint ?? null) ||
          prevSide.previewHandle !== (item.meta?.previewHandle ?? null) ||
          (prevSide.metadata?.format ?? null) !== (item.meta?.format ?? null)
        ) {
          anySideIdentityChanged = true;
          break;
        }
      }

      if (anySideIdentityChanged) {
        generation += 1;
      }
      const capturedGeneration = generation;
      activeContext = nextContext;

      const releaseTasks: Promise<void>[] = [];
      const resolveTasks: Promise<void>[] = [];

      for (const { side, meta } of sidesToSync) {
        if (meta === null) {
          releaseTasks.push(releaseSideLease(side));
          revokeSideObjectUrl(side);
          setSideState(side, makeMissingSideState(side));
          continue;
        }

        if (!isSupportedImageFormat(meta.format)) {
          releaseTasks.push(releaseSideLease(side));
          revokeSideObjectUrl(side);
          setSideState(side, {
            side,
            status: 'error',
            metadata: meta,
            src: null,
            errorMessage: `不支持的图片预览格式：${meta.format}`,
            securityViolations: [],
            previewHandle: meta.previewHandle,
            fingerprint: meta.fingerprint,
          });
          continue;
        }

        if (meta.previewHandle === null || meta.previewHandle.trim().length === 0) {
          releaseTasks.push(releaseSideLease(side));
          revokeSideObjectUrl(side);
          setSideState(side, {
            side,
            status: 'error',
            metadata: meta,
            src: null,
            errorMessage: extractSideDiagnosticMessage(diff, side, meta),
            securityViolations: [],
            previewHandle: null,
            fingerprint: meta.fingerprint,
          });
          continue;
        }

        const reqCtx: ImagePreviewRequestContext = {
          repoId: diff.repoId,
          repoPath: diff.repoPath,
          basis: diff.basis,
          stateVersion: diff.stateVersion,
          indexVersion: diff.indexVersion,
          side,
          fingerprint: meta.fingerprint,
          previewHandle: meta.previewHandle,
          format: meta.format,
        };
        const fullKey = makeSideIdentityKey(reqCtx);
        const existingLease = activeLeases.get(side);

        // 若该侧已有不同身份的旧句柄，立刻释放旧句柄并回收旧 Object URL
        if (existingLease !== undefined && existingLease.fullKey !== fullKey) {
          releaseTasks.push(releaseSideLease(side));
          revokeSideObjectUrl(side);
        }

        const lease: TrackedHandleLease =
          existingLease !== undefined && existingLease.fullKey === fullKey && !existingLease.released
            ? existingLease
            : {
                side,
                handle: meta.previewHandle,
                repoId: diff.repoId,
                fullKey,
                released: false,
              };
        activeLeases.set(side, lease);

        // 1. 优先消费外部同步注入的 previewSources（同样严格走字节审计 + 组件内 createObjectURL）
        const provided = lookupProvidedPreviewSource(previewSources, side, meta);
        if (provided !== null) {
          const existingUrl = activeObjectUrls.get(side);
          const currentSide = getSideState(side);
          if (
            !anySideIdentityChanged &&
            existingUrl !== undefined &&
            !existingUrl.revoked &&
            existingUrl.fullKey === fullKey &&
            existingUrl.sourceRef === provided &&
            currentSide.status === 'ready'
          ) {
            continue;
          }

          revokeSideObjectUrl(side);
          const audit = extractAndAuditPreviewInput(provided, meta.format, reqCtx);
          if (!audit.safe || audit.sanitizedBytes === null || audit.canonicalMime === null) {
            setSideState(side, {
              side,
              status: audit.failureKind ?? 'blocked',
              metadata: meta,
              src: null,
              errorMessage: audit.reason,
              securityViolations: audit.violations,
              previewHandle: meta.previewHandle,
              fingerprint: meta.fingerprint,
            });
            continue;
          }

          try {
            const objectUrl = createAuditedBlobUrl(audit.sanitizedBytes, audit.canonicalMime);
            activeObjectUrls.set(side, {
              url: objectUrl,
              fullKey,
              sourceRef: provided,
              revoked: false,
            });
            setSideState(side, {
              side,
              status: 'ready',
              metadata: meta,
              src: objectUrl,
              errorMessage: null,
              securityViolations: [],
              previewHandle: meta.previewHandle,
              fingerprint: meta.fingerprint,
            });
          } catch (err) {
            const normalized = normalizeCommandError(err);
            setSideState(side, {
              side,
              status: 'error',
              metadata: meta,
              src: null,
              errorMessage: `[${normalized.code}] ${normalized.message}`,
              securityViolations: [],
              previewHandle: meta.previewHandle,
              fingerprint: meta.fingerprint,
            });
          }
          continue;
        }

        // 同身份且已就绪或加载中时幂等复用，避免重复触发解析
        const currentSide = getSideState(side);
        if (
          !anySideIdentityChanged &&
          existingLease !== undefined &&
          existingLease.fullKey === fullKey &&
          (currentSide.status === 'ready' ||
            currentSide.status === 'loading' ||
            currentSide.status === 'blocked')
        ) {
          continue;
        }

        // 2. 存在异步 resolvePreview 时，拉取实际字节并严格审计后再创建受控 Blob Object URL
        if (resolvePreview !== undefined) {
          revokeSideObjectUrl(side);
          setSideState(side, {
            side,
            status: 'loading',
            metadata: meta,
            src: null,
            errorMessage: null,
            securityViolations: [],
            previewHandle: meta.previewHandle,
            fingerprint: meta.fingerprint,
          });

          const task = (async (): Promise<void> => {
            try {
              const rawResult = await resolvePreview(reqCtx);
              const staleReason = detectStaleReason(reqCtx, capturedGeneration);

              if (staleReason !== null) {
                droppedStaleCount += 1;
                lastDroppedReason = staleReason;
                await safeReleaseLease(lease);
                emitChange();
                return;
              }

              if (rawResult === null) {
                setSideState(side, {
                  side,
                  status: 'error',
                  metadata: meta,
                  src: null,
                  errorMessage: '未能获取图片预览数据，已安全降级为错误态。',
                  securityViolations: [],
                  previewHandle: meta.previewHandle,
                  fingerprint: meta.fingerprint,
                });
                emitChange();
                return;
              }

              const audit = extractAndAuditPreviewInput(rawResult, meta.format, reqCtx);
              if (!audit.safe || audit.sanitizedBytes === null || audit.canonicalMime === null) {
                setSideState(side, {
                  side,
                  status: audit.failureKind ?? 'blocked',
                  metadata: meta,
                  src: null,
                  errorMessage: audit.reason,
                  securityViolations: audit.violations,
                  previewHandle: meta.previewHandle,
                  fingerprint: meta.fingerprint,
                });
                emitChange();
                return;
              }

              const objectUrl = createAuditedBlobUrl(audit.sanitizedBytes, audit.canonicalMime);
              const postCreateStale = detectStaleReason(reqCtx, capturedGeneration);
              if (postCreateStale !== null) {
                safeRevokeUrl(objectUrl);
                droppedStaleCount += 1;
                lastDroppedReason = postCreateStale;
                await safeReleaseLease(lease);
                emitChange();
                return;
              }

              revokeSideObjectUrl(side);
              activeObjectUrls.set(side, {
                url: objectUrl,
                fullKey,
                sourceRef: null,
                revoked: false,
              });

              setSideState(side, {
                side,
                status: 'ready',
                metadata: meta,
                src: objectUrl,
                errorMessage: null,
                securityViolations: [],
                previewHandle: meta.previewHandle,
                fingerprint: meta.fingerprint,
              });
              emitChange();
            } catch (err) {
              const staleReason = detectStaleReason(reqCtx, capturedGeneration);
              if (staleReason !== null) {
                droppedStaleCount += 1;
                lastDroppedReason = staleReason;
                await safeReleaseLease(lease);
                emitChange();
                return;
              }
              const normalized = normalizeCommandError(err);
              setSideState(side, {
                side,
                status: 'error',
                metadata: meta,
                src: null,
                errorMessage: `[${normalized.code}] ${normalized.message}`,
                securityViolations: [],
                previewHandle: meta.previewHandle,
                fingerprint: meta.fingerprint,
              });
              emitChange();
            }
          })();

          resolveTasks.push(task);
          continue;
        }

        // 3. 既未传入 previewSources 也未注入 resolvePreview：安全保持待加载占位态
        revokeSideObjectUrl(side);
        setSideState(side, {
          side,
          status: 'idle',
          metadata: meta,
          src: null,
          errorMessage: null,
          securityViolations: [],
          previewHandle: meta.previewHandle,
          fingerprint: meta.fingerprint,
        });
      }

      emitChange();
      await Promise.allSettled([...releaseTasks, ...resolveTasks]);
    }

    function markImageLoadError(
      side: 'old' | 'new',
      previewHandle: string | null,
      reason?: string,
    ): void {
      if (disposed) {
        return;
      }
      const current = getSideState(side);
      if (current.previewHandle !== previewHandle || current.metadata === null) {
        return;
      }
      revokeSideObjectUrl(side);
      setSideState(side, {
        ...current,
        status: 'error',
        src: null,
        errorMessage: reason ?? '图片解码或渲染失败，请检查文件是否损坏。',
      });
      emitChange();
    }

    function subscribe(listener: (state: ImagePreviewSessionState) => void): () => void {
      listeners.add(listener);
      return () => {
        listeners.delete(listener);
      };
    }

    async function dispose(): Promise<void> {
      if (disposed) {
        return;
      }
      disposed = true;
      await releaseAll();
      listeners.clear();
    }

    return {
      getState: snapshotState,
      subscribe,
      sync,
      markImageLoadError,
      releaseAll,
      dispose,
    };
  }
</script>

<script lang="ts">
  // 图片差异并排对比视图组件：仅用安全 <img> 展示六类图片，严格拦截脚本/外链并管理预览句柄生命周期
  import { untrack } from 'svelte';

  let {
    diff,
    resolvePreview,
    releasePreview,
    previewSources,
  }: ImageDiffProps = $props();

  let managerState = $state<ImagePreviewSessionState | null>(null);
  let activeManager = $state.raw<ImagePreviewSessionManager | null>(null);
  let localImageErrors = $state<{ old: string | null; new: string | null }>({
    old: null,
    new: null,
  });

  const deltaSummary = $derived<ImageDeltaSummary>(computeImageDeltaSummary(diff.imageDiff));
  const mixedMeta = $derived<ImageMixedHeaderMeta>(buildImageMixedHeaderMeta(diff));

  const syncOldSide = $derived<ImagePreviewSideState>(
    evaluateSideSynchronously('old', diff.imageDiff?.oldSide ?? null, diff, previewSources),
  );
  const syncNewSide = $derived<ImagePreviewSideState>(
    evaluateSideSynchronously('new', diff.imageDiff?.newSide ?? null, diff, previewSources),
  );

  // 客户端挂载时创建预览会话管理器并在卸载时自动释放全部 previewHandle 与 Object URL
  $effect(() => {
    const currentResolver = resolvePreview;
    const currentReleaser = releasePreview;

    const manager = createImagePreviewSessionManager({
      resolvePreview: currentResolver,
      releasePreview: currentReleaser,
    });
    activeManager = manager;

    const unsubscribe = manager.subscribe((nextState) => {
      untrack(() => {
        managerState = nextState;
      });
    });

    untrack(() => {
      managerState = manager.getState();
    });

    return () => {
      unsubscribe();
      untrack(() => {
        if (activeManager === manager) {
          activeManager = null;
        }
      });
      void manager.dispose();
    };
  });

  // 同步当前 diff 与 previewSources 至会话管理器：文件/基准/版本变更时自动释放旧句柄并拦截迟到响应
  $effect(() => {
    const currentManager = activeManager;
    const currentDiff = diff;
    const currentSources = previewSources;
    // 显式追踪完整身份字段变化，确保任一版本、路径、基准或句柄变更均即时触发重同步
    const _repoId = currentDiff.repoId;
    const _repoPath = currentDiff.repoPath;
    const _basis = currentDiff.basis;
    const _stateVersion = currentDiff.stateVersion;
    const _indexVersion = currentDiff.indexVersion;
    const _sourceFingerprint = currentDiff.sourceFingerprint;
    const _contentText = currentDiff.contentText;
    const _oldFp = currentDiff.imageDiff?.oldSide?.fingerprint ?? null;
    const _oldHandle = currentDiff.imageDiff?.oldSide?.previewHandle ?? null;
    const _oldFormat = currentDiff.imageDiff?.oldSide?.format ?? null;
    const _newFp = currentDiff.imageDiff?.newSide?.fingerprint ?? null;
    const _newHandle = currentDiff.imageDiff?.newSide?.previewHandle ?? null;
    const _newFormat = currentDiff.imageDiff?.newSide?.format ?? null;

    void _repoId;
    void _repoPath;
    void _basis;
    void _stateVersion;
    void _indexVersion;
    void _sourceFingerprint;
    void _contentText;
    void _oldFp;
    void _oldHandle;
    void _oldFormat;
    void _newFp;
    void _newHandle;
    void _newFormat;

    untrack(() => {
      localImageErrors = { old: null, new: null };
      if (currentManager !== null) {
        void currentManager.sync(currentDiff, currentSources);
      }
    });
  });

  const effectiveOldSide = $derived.by<ImagePreviewSideState>(() => {
    const base =
      managerState !== null && isSessionAlignedWithDiff(managerState, diff)
        ? managerState.oldSide
        : syncOldSide;
    if (localImageErrors.old !== null && base.status === 'ready') {
      return {
        ...base,
        status: 'error',
        src: null,
        errorMessage: localImageErrors.old,
      };
    }
    return base;
  });

  const effectiveNewSide = $derived.by<ImagePreviewSideState>(() => {
    const base =
      managerState !== null && isSessionAlignedWithDiff(managerState, diff)
        ? managerState.newSide
        : syncNewSide;
    if (localImageErrors.new !== null && base.status === 'ready') {
      return {
        ...base,
        status: 'error',
        src: null,
        errorMessage: localImageErrors.new,
      };
    }
    return base;
  });

  const changeKindLabel = $derived.by<string>(() => {
    switch (deltaSummary.changeKind) {
      case 'added':
        return '新增图片 (Added)';
      case 'deleted':
        return '已删除图片 (Deleted)';
      case 'modified':
        return '图片变更 (Modified)';
      case 'empty':
        return '无图片数据';
    }
  });

  function handleSideImageError(side: 'old' | 'new', previewHandle: string | null): void {
    const errorMsg = '图片加载失败或文件已损坏，已切换为受控错误提示。';
    if (activeManager !== null) {
      activeManager.markImageLoadError(side, previewHandle, errorMsg);
    } else {
      localImageErrors = {
        ...localImageErrors,
        [side]: errorMsg,
      };
    }
  }
</script>

<section
  class="image-diff-viewer"
  data-testid="image-diff-viewer"
  data-basis={diff.basis}
  data-change-kind={deltaSummary.changeKind}
  aria-label="图片差异并排对比视图"
>
  <!-- 顶部变化摘要条：变更状态、尺寸变化、字节体积增减与混合改动元信息徽标 -->
  <header class="image-diff-header" data-testid="image-diff-delta-summary">
    <div class="image-summary-primary">
      <span
        class={[
          'change-kind-badge',
          deltaSummary.changeKind === 'added' && 'change-kind-added',
          deltaSummary.changeKind === 'deleted' && 'change-kind-deleted',
          deltaSummary.changeKind === 'modified' && 'change-kind-modified',
        ]}
        data-testid="image-diff-change-badge"
      >
        {changeKindLabel}
      </span>
      <span class="basis-pill" data-testid="image-diff-basis-badge">{diff.basis}</span>
      <span class="delta-metric" data-testid="image-diff-dimension-delta">
        尺寸：{deltaSummary.dimensionChangeText}
      </span>
      <span class="delta-metric" data-testid="image-diff-byte-delta">
        体积：{deltaSummary.byteDeltaText}
      </span>
    </div>

    {#if mixedMeta.hasRename || mixedMeta.hasModeChange}
      <div class="mixed-meta-row" data-testid="image-diff-mixed-meta">
        {#if mixedMeta.renameText !== null}
          <span class="mixed-meta-badge mixed-meta-rename" data-testid="image-diff-meta-rename">
            重命名：{mixedMeta.renameText}
          </span>
        {/if}
        {#if mixedMeta.modeChangeText !== null}
          <span class="mixed-meta-badge mixed-meta-mode" data-testid="image-diff-meta-mode">
            权限变更：{mixedMeta.modeChangeText}
          </span>
        {/if}
      </div>
    {/if}
  </header>

  <!-- 左右双栏并排对比面板 -->
  <div class="image-diff-panels">
    <!-- 旧版本面板 -->
    <article
      class="image-side-panel"
      data-testid="image-diff-old-panel"
      data-side="old"
      data-side-status={effectiveOldSide.status}
      aria-label="旧版本图片对比面板"
    >
      <header class="side-panel-header">
        <div class="side-title-row">
          <strong class="side-title">旧版本 (Old)</strong>
          {#if deltaSummary.changeKind === 'deleted'}
            <span class="side-state-tag side-state-deleted">Deleted</span>
          {:else if deltaSummary.changeKind === 'added'}
            <span class="side-state-tag side-state-missing">缺侧</span>
          {/if}
        </div>
        <span class="side-meta-text" data-testid="image-diff-old-meta">
          {#if effectiveOldSide.metadata !== null}
            {formatSideMetaLine(effectiveOldSide.metadata)}
          {:else}
            旧版本不存在（Added）
          {/if}
        </span>
      </header>

      <div class="side-stage">
        {#if effectiveOldSide.status === 'missing'}
          <div class="side-notice side-notice-missing" data-testid="image-diff-missing-old">
            <strong class="notice-title">新增图片（Added）</strong>
            <p class="notice-desc">当前对比基准下旧版本不存在，不伪造旧侧图片内容。</p>
          </div>
        {:else if effectiveOldSide.status === 'blocked'}
          <div
            class="side-notice side-notice-blocked"
            data-testid="image-diff-security-blocked-old"
            role="alert"
          >
            <strong class="notice-title">已拦截不安全图片预览</strong>
            <p class="notice-desc">
              {effectiveOldSide.errorMessage ?? '该图片包含受禁脚本或外部资源引用，已阻止渲染。'}
            </p>
          </div>
        {:else if effectiveOldSide.status === 'error'}
          <div
            class="side-notice side-notice-error"
            data-testid="image-diff-side-error-old"
            role="alert"
          >
            <strong class="notice-title">旧版本预览不可用</strong>
            <p class="notice-desc">
              {effectiveOldSide.errorMessage ?? '图片已损坏或超出预览上限，已安全禁用预览。'}
            </p>
          </div>
        {:else if effectiveOldSide.status === 'loading'}
          <div
            class="side-notice side-notice-loading"
            data-testid="image-diff-loading-old"
            role="status"
            aria-live="polite"
          >
            正在安全加载旧版本图片预览...
          </div>
        {:else if effectiveOldSide.status === 'ready' && effectiveOldSide.src !== null}
          <div class="preview-frame">
            <img
              class="preview-image"
              data-testid="image-diff-img-old"
              src={effectiveOldSide.src}
              alt={`旧版本图片预览：${diff.displayPath}`}
              decoding="async"
              referrerpolicy="no-referrer"
              onerror={() => handleSideImageError('old', effectiveOldSide.previewHandle)}
            />
          </div>
        {:else}
          <div class="side-notice side-notice-idle" data-testid="image-diff-placeholder-old">
            已识别旧版本图片元数据，等待安全预览句柄加载。
          </div>
        {/if}
      </div>
    </article>

    <!-- 新版本面板 -->
    <article
      class="image-side-panel"
      data-testid="image-diff-new-panel"
      data-side="new"
      data-side-status={effectiveNewSide.status}
      aria-label="新版本图片对比面板"
    >
      <header class="side-panel-header">
        <div class="side-title-row">
          <strong class="side-title">新版本 (New)</strong>
          {#if deltaSummary.changeKind === 'added'}
            <span class="side-state-tag side-state-added">Added</span>
          {:else if deltaSummary.changeKind === 'deleted'}
            <span class="side-state-tag side-state-missing">缺侧</span>
          {/if}
        </div>
        <span class="side-meta-text" data-testid="image-diff-new-meta">
          {#if effectiveNewSide.metadata !== null}
            {formatSideMetaLine(effectiveNewSide.metadata)}
          {:else}
            新版本不存在（Deleted）
          {/if}
        </span>
      </header>

      <div class="side-stage">
        {#if effectiveNewSide.status === 'missing'}
          <div class="side-notice side-notice-missing" data-testid="image-diff-missing-new">
            <strong class="notice-title">已删除图片（Deleted）</strong>
            <p class="notice-desc">当前对比基准下新版本不存在，不伪造新侧图片内容。</p>
          </div>
        {:else if effectiveNewSide.status === 'blocked'}
          <div
            class="side-notice side-notice-blocked"
            data-testid="image-diff-security-blocked-new"
            role="alert"
          >
            <strong class="notice-title">已拦截不安全图片预览</strong>
            <p class="notice-desc">
              {effectiveNewSide.errorMessage ?? '该图片包含受禁脚本或外部资源引用，已阻止渲染。'}
            </p>
          </div>
        {:else if effectiveNewSide.status === 'error'}
          <div
            class="side-notice side-notice-error"
            data-testid="image-diff-side-error-new"
            role="alert"
          >
            <strong class="notice-title">新版本预览不可用</strong>
            <p class="notice-desc">
              {effectiveNewSide.errorMessage ?? '图片已损坏或超出预览上限，已安全禁用预览。'}
            </p>
          </div>
        {:else if effectiveNewSide.status === 'loading'}
          <div
            class="side-notice side-notice-loading"
            data-testid="image-diff-loading-new"
            role="status"
            aria-live="polite"
          >
            正在安全加载新版本图片预览...
          </div>
        {:else if effectiveNewSide.status === 'ready' && effectiveNewSide.src !== null}
          <div class="preview-frame">
            <img
              class="preview-image"
              data-testid="image-diff-img-new"
              src={effectiveNewSide.src}
              alt={`新版本图片预览：${diff.displayPath}`}
              decoding="async"
              referrerpolicy="no-referrer"
              onerror={() => handleSideImageError('new', effectiveNewSide.previewHandle)}
            />
          </div>
        {:else}
          <div class="side-notice side-notice-idle" data-testid="image-diff-placeholder-new">
            已识别新版本图片元数据，等待安全预览句柄加载。
          </div>
        {/if}
      </div>
    </article>
  </div>
</section>

<style>
  .image-diff-viewer {
    display: flex;
    flex-direction: column;
    flex: 1;
    min-height: 0;
    min-width: 0;
    overflow: auto;
    padding: var(--space-3);
    gap: var(--space-3);
    background: var(--bg-panel);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-sm);
    line-height: var(--line-height-base);
  }

  .image-diff-header {
    display: flex;
    flex-direction: column;
    gap: var(--space-2);
    padding: var(--space-2) var(--space-3);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-md);
    background: var(--bg-surface);
    flex-shrink: 0;
  }

  .image-summary-primary,
  .mixed-meta-row {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-2);
  }

  .change-kind-badge,
  .basis-pill,
  .side-state-tag {
    display: inline-flex;
    align-items: center;
    padding: var(--space-half) var(--space-2);
    border-radius: var(--radius-pill);
    border: var(--space-hairline) solid var(--border-subtle);
    background: var(--bg-panel);
    color: var(--text-secondary);
    font-size: var(--font-size-xs);
    font-weight: 600;
    white-space: nowrap;
  }

  .change-kind-added,
  .side-state-added {
    background: var(--diff-add-bg);
    color: var(--diff-add-text);
    border-color: var(--border-strong);
  }

  .change-kind-deleted,
  .side-state-deleted {
    background: var(--diff-del-bg);
    color: var(--diff-del-text);
    border-color: var(--border-strong);
  }

  .change-kind-modified {
    background: var(--bg-selected);
    color: var(--text-primary);
    border-color: var(--accent-primary);
  }

  .side-state-missing {
    background: var(--bg-surface-hover);
    color: var(--text-muted);
  }

  .delta-metric {
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    color: var(--text-primary);
  }

  .mixed-meta-badge {
    padding: var(--space-half) var(--space-2);
    border-radius: var(--radius-sm);
    border: var(--space-hairline) solid var(--border-subtle);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
  }

  .mixed-meta-rename {
    background: var(--bg-selected);
    color: var(--text-primary);
  }

  .mixed-meta-mode {
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
  }

  .image-diff-panels {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(min(100%, var(--image-preview-min-height)), 1fr));
    gap: var(--space-3);
    flex: 1;
    min-height: 0;
  }

  .image-side-panel {
    display: flex;
    flex-direction: column;
    min-width: 0;
    min-height: 0;
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-md);
    background: var(--bg-surface);
    overflow: hidden;
  }

  .side-panel-header {
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
    padding: var(--space-2) var(--space-3);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
    background: var(--bg-toolbar);
    flex-shrink: 0;
  }

  .side-title-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
  }

  .side-title {
    font-size: var(--font-size-sm);
    font-weight: 600;
    color: var(--text-primary);
  }

  .side-meta-text {
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    color: var(--text-secondary);
    word-break: break-word;
    user-select: text;
    -webkit-user-select: text;
  }

  .side-stage {
    display: flex;
    flex: 1;
    align-items: center;
    justify-content: center;
    min-height: var(--image-preview-min-height);
    padding: var(--space-3);
    background-color: var(--image-checker-a);
    background-image:
      linear-gradient(45deg, var(--image-checker-b) 25%, transparent 25%),
      linear-gradient(-45deg, var(--image-checker-b) 25%, transparent 25%),
      linear-gradient(45deg, transparent 75%, var(--image-checker-b) 75%),
      linear-gradient(-45deg, transparent 75%, var(--image-checker-b) 75%);
    background-size: var(--image-checker-size) var(--image-checker-size);
    background-position:
      0 0,
      0 calc(var(--image-checker-size) / 2),
      calc(var(--image-checker-size) / 2) calc(var(--image-checker-size) / -2),
      calc(var(--image-checker-size) / -2) 0;
  }

  .preview-frame {
    display: flex;
    align-items: center;
    justify-content: center;
    width: 100%;
    height: 100%;
    min-width: 0;
    min-height: 0;
  }

  .preview-image {
    display: block;
    max-width: 100%;
    max-height: var(--image-preview-max-height);
    object-fit: contain;
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: transparent;
  }

  .side-notice {
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
    width: 100%;
    padding: var(--space-3);
    border-radius: var(--radius-sm);
    border: var(--space-hairline) solid var(--border-subtle);
    background: var(--bg-surface);
    color: var(--text-secondary);
    font-size: var(--font-size-xs);
  }

  .side-notice-missing,
  .side-notice-idle,
  .side-notice-loading {
    background: var(--bg-surface);
    color: var(--text-secondary);
  }

  .side-notice-blocked {
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
    border-color: var(--border-strong);
  }

  .side-notice-error {
    background: var(--status-error-bg);
    color: var(--status-error-text);
    border-color: var(--border-strong);
  }

  .notice-title {
    font-size: var(--font-size-sm);
    font-weight: 600;
  }

  .notice-desc {
    margin: 0;
    font-size: var(--font-size-xs);
    word-break: break-word;
  }
</style>
