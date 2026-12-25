import type {
  ImagePreviewRequestContext,
  ResolvePreviewResult,
  SvgSecurityValidationResult,
  ImagePreviewAuditResult,
} from './imagePreviewModel';
import {
  SVG_OPEN_TAG_RE,
  SVG_SCRIPT_TAG_RE,
  SVG_FOREIGN_OBJECT_RE,
  SVG_IFRAME_TAG_RE,
  SVG_OBJECT_TAG_RE,
  SVG_EMBED_TAG_RE,
  SVG_HTML_EMBED_TAG_RE,
  SVG_XML_STYLESHEET_RE,
  SVG_DTD_ENTITY_RE,
  SVG_EVENT_HANDLER_RE,
  SVG_DANGEROUS_ANIMATE_ATTR_RE,
  SVG_JAVASCRIPT_PROTO_RE,
  SVG_VBSCRIPT_PROTO_RE,
  SVG_DATA_HTML_RE,
  SVG_FILE_PROTO_RE,
  SVG_CSS_IMPORT_RE,
  SVG_CSS_URL_CALL_RE,
  SVG_CSS_UNCLOSED_URL_RE,
  SVG_LOCAL_FRAGMENT_RE,
  SVG_HREF_ATTR_RE,
  SVG_SAFE_XMLNS_ATTR_RE,
  SVG_HTTP_URL_RE,
  SVG_PROTOCOL_RELATIVE_RE,
  DATA_IMAGE_URI_RE,
  CONTROL_CHARS_RE,
  decodeNumericEntities,
  decodeCssEscapes,
  stripCssUrlQuotes,
  decodeBase64ToBytes,
  copyToStandaloneBytes,
  decodeStrictUtf8SvgBytes,
  normalizeImageFormat,
  getCanonicalMimeForFormat,
  inferFormatFromMime,
  hasExpectedRasterMagic,
  isSupportedImageFormat,
} from './imagePreviewEncoding';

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
export function isMimeCompatibleWithFormat(mimeSubtype: string, format: string): boolean {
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
export function extractMimeEssence(rawMime: string | undefined): string | null {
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
export function decodeSafeDataImageUriToPayload(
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
