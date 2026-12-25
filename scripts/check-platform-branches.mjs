#!/usr/bin/env node
// 跨平台图标校验、全仓库 Rust #[cfg] 三元组双向差集门禁、同源适配器替代编译与故障注入自检脚本

import { spawnSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const repoRoot = path.resolve(__dirname, '..');
const tauriDir = path.join(repoRoot, 'src-tauri');
const tauriConfPath = path.join(tauriDir, 'tauri.conf.json');
const platformRsPath = path.join(tauriDir, 'src', 'platform.rs');
const cargoLockPath = path.join(tauriDir, 'Cargo.lock');

const TARGET_MATRIX = [
  'aarch64-apple-darwin',
  'x86_64-apple-darwin',
  'x86_64-pc-windows-msvc',
];

/**
 * 全仓库冻结的 Rust 平台条件分支三元组清单：
 * (relativeFilePath, cfgExpr, enclosingItemOrSignature)
 * 任何新增、删除或等量替换为未登记入口的 #[cfg(...)] 平台分支都会触发双向差集失败。
 */
const REGISTERED_PLATFORM_CFG_MANIFEST = [
  {
    file: 'src-tauri/src/platform.rs',
    cfgExpr: 'cfg(target_os = "windows")',
    item: 'pub mod os_adapter',
  },
  {
    file: 'src-tauri/src/platform.rs',
    cfgExpr: 'cfg(target_os = "windows")',
    item: 'pub use os_adapter::CurrentOsAdapter as WindowsOsAdapter',
  },
  {
    file: 'src-tauri/src/platform.rs',
    cfgExpr: 'cfg(target_os = "macos")',
    item: 'pub mod os_adapter',
  },
  {
    file: 'src-tauri/src/platform.rs',
    cfgExpr: 'cfg(target_os = "macos")',
    item: 'pub use os_adapter::CurrentOsAdapter as MacOsAdapter',
  },
  {
    file: 'src-tauri/src/platform.rs',
    cfgExpr: 'cfg(target_os = "linux")',
    item: 'pub mod os_adapter',
  },
  {
    file: 'src-tauri/src/platform.rs',
    cfgExpr: 'cfg(target_os = "linux")',
    item: 'pub use os_adapter::CurrentOsAdapter as LinuxOsAdapter',
  },
];

const REQUIRED_ANCHORS = [
  { label: '#[cfg(target_os = "windows")]', pattern: /#\[cfg\(target_os\s*=\s*"windows"\)\]/g },
  { label: '#[cfg(target_os = "macos")]', pattern: /#\[cfg\(target_os\s*=\s*"macos"\)\]/g },
  { label: '#[cfg(target_os = "linux")]', pattern: /#\[cfg\(target_os\s*=\s*"linux"\)\]/g },
  { label: 'pub trait WindowsFlagsSink', pattern: /pub\s+trait\s+WindowsFlagsSink\b/g },
  { label: 'pub trait ProcessCommandAdapter', pattern: /pub\s+trait\s+ProcessCommandAdapter\b/g },
  { label: 'pub struct RecordingCommandAdapter', pattern: /pub\s+struct\s+RecordingCommandAdapter\b/g },
  { label: 'pub trait PlatformOsAdapter', pattern: /pub\s+trait\s+PlatformOsAdapter\b/g },
  { label: 'pub fn apply_windows_os_policy_to', pattern: /pub\s+fn\s+apply_windows_os_policy_to\b/g },
  { label: 'pub fn apply_windows_os_policy', pattern: /pub\s+fn\s+apply_windows_os_policy\b/g },
  {
    label: 'pub fn apply_platform_process_flags_with_adapter',
    pattern: /pub\s+fn\s+apply_platform_process_flags_with_adapter\b/g,
  },
  {
    label: 'pub fn configure_command_with_adapter',
    pattern: /pub\s+fn\s+configure_command_with_adapter\b/g,
  },
  { label: 'cmd.creation_flags(flags)', pattern: /\bcmd\.creation_flags\s*\(\s*flags\s*\)/g },
  { label: 'CREATE_NO_WINDOW', pattern: /\bCREATE_NO_WINDOW\b/g },
  { label: 'GIT_TERMINAL_PROMPT', pattern: /\bGIT_TERMINAL_PROMPT\b/g },
  { label: 'CancellationPolicy::ProcessTree', pattern: /CancellationPolicy::ProcessTree\b/g },
  { label: 'mod platform_args', pattern: /\bmod\s+platform_args\b/g },
];

const PLATFORM_CFG_KEYWORD_REGEX =
  /\b(?:windows|macos|linux|unix|target_os|target_family|target_arch|target_env|target_pointer_width)\b/;

function fail(message) {
  console.error(`[check-platform-branches] FAIL: ${message}`);
  process.exit(1);
}

/**
 * Step 0: 校验 tauri.conf.json 图标配置与 macOS/Windows 图标资源文件头合法性。
 */
function verifyPlatformIcons() {
  console.log('[check-platform-branches] Step 0: Checking cross-platform bundle icons...');
  if (!fs.existsSync(tauriConfPath)) {
    throw new Error(`Missing tauri.conf.json at ${tauriConfPath}`);
  }
  const conf = JSON.parse(fs.readFileSync(tauriConfPath, 'utf8'));
  const iconList = conf?.bundle?.icon;
  if (!Array.isArray(iconList)) {
    throw new Error('tauri.conf.json bundle.icon must be an array');
  }

  for (const requiredIcon of ['icons/icon.png', 'icons/icon.ico']) {
    if (!iconList.includes(requiredIcon)) {
      throw new Error(`tauri.conf.json bundle.icon is missing "${requiredIcon}"`);
    }
  }

  // 校验 icon.png（PNG 魔数 + IHDR 宽高 > 0）
  const pngPath = path.join(tauriDir, 'icons', 'icon.png');
  if (!fs.existsSync(pngPath)) {
    throw new Error(`Missing icon asset: ${pngPath}`);
  }
  const pngBuf = fs.readFileSync(pngPath);
  const pngSig = Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]);
  if (pngBuf.length < 24 || !pngBuf.subarray(0, 8).equals(pngSig)) {
    throw new Error(`Invalid PNG header in ${pngPath}`);
  }
  const ihdrType = pngBuf.subarray(12, 16).toString('ascii');
  if (ihdrType !== 'IHDR') {
    throw new Error(`Missing IHDR chunk in ${pngPath}`);
  }
  const pngWidth = pngBuf.readUInt32BE(16);
  const pngHeight = pngBuf.readUInt32BE(20);
  if (pngWidth === 0 || pngHeight === 0) {
    throw new Error(`Invalid PNG dimensions (${pngWidth}x${pngHeight}) in ${pngPath}`);
  }

  // 校验 icon.ico（ICO 魔数 00 00 01 00 + >=2 个有效图标目录项）
  const icoPath = path.join(tauriDir, 'icons', 'icon.ico');
  if (!fs.existsSync(icoPath)) {
    throw new Error(`Missing icon asset: ${icoPath}`);
  }
  const icoBuf = fs.readFileSync(icoPath);
  if (icoBuf.length < 6) {
    throw new Error(`Invalid ICO file size in ${icoPath}`);
  }
  const icoReserved = icoBuf.readUInt16LE(0);
  const icoType = icoBuf.readUInt16LE(2);
  const icoCount = icoBuf.readUInt16LE(4);
  if (icoReserved !== 0 || icoType !== 1 || icoCount < 2) {
    throw new Error(
      `Invalid ICO header in ${icoPath} (reserved=${icoReserved}, type=${icoType}, count=${icoCount})`,
    );
  }
  if (icoBuf.length < 6 + icoCount * 16) {
    throw new Error(`Truncated ICO directory entries in ${icoPath}`);
  }
  const sizes = [];
  for (let i = 0; i < icoCount; i += 1) {
    const base = 6 + i * 16;
    const rawW = icoBuf.readUInt8(base);
    const rawH = icoBuf.readUInt8(base + 1);
    const width = rawW === 0 ? 256 : rawW;
    const height = rawH === 0 ? 256 : rawH;
    const bytesInRes = icoBuf.readUInt32LE(base + 8);
    const imageOffset = icoBuf.readUInt32LE(base + 12);
    if (bytesInRes === 0 || imageOffset + bytesInRes > icoBuf.length) {
      throw new Error(`Corrupt ICO directory entry #${i} in ${icoPath}`);
    }
    sizes.push(`${width}x${height}`);
  }

  console.log(
    `  - bundle.icon OK: icon.png (${pngWidth}x${pngHeight}), icon.ico (${icoCount} entries: ${sizes.join(', ')})`,
  );
}

/**
 * 递归收集 src-tauri/ 下全部 .rs 源文件（仅排除 target/ 目录）。
 */
function collectRustFiles() {
  const result = new Map();
  const walk = (dir) => {
    for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
      if (entry.name === 'target') {
        continue;
      }
      const fullPath = path.join(dir, entry.name);
      if (entry.isDirectory()) {
        walk(fullPath);
      } else if (entry.isFile() && entry.name.endsWith('.rs')) {
        const rel = path.relative(repoRoot, fullPath).split(path.sep).join('/');
        result.set(rel, fs.readFileSync(fullPath, 'utf8'));
      }
    }
  };

  if (fs.existsSync(tauriDir)) {
    walk(tauriDir);
  }
  return result;
}

/**
 * 跳过空白与 Rust 单行/可嵌套块注释，返回下一个非注释字符下标。
 */
function skipWhitespaceAndComments(source, startIdx) {
  let i = startIdx;
  while (i < source.length) {
    const ch = source[i];
    if (/\s/.test(ch)) {
      i += 1;
      continue;
    }
    if (ch === '/' && source[i + 1] === '/') {
      i += 2;
      while (i < source.length && source[i] !== '\n') {
        i += 1;
      }
      continue;
    }
    if (ch === '/' && source[i + 1] === '*') {
      i += 2;
      let blockDepth = 1;
      while (i < source.length && blockDepth > 0) {
        if (source[i] === '/' && source[i + 1] === '*') {
          blockDepth += 1;
          i += 2;
        } else if (source[i] === '*' && source[i + 1] === '/') {
          blockDepth -= 1;
          i += 2;
        } else {
          i += 1;
        }
      }
      continue;
    }
    break;
  }
  return i;
}

/**
 * 若 idx 指向 Rust 字符串、字节串、原始字符串或字符字面量起始位置，返回结束下标；否则返回 -1（避免误判生命周期 'a）。
 */
function skipRustStringOrChar(source, idx) {
  const ch = source[idx];
  const prev = idx > 0 ? source[idx - 1] : '';
  const prevIsIdent = /[A-Za-z0-9_]/.test(prev);

  // 原始字符串 r"..." / r#"..."# / br"..." / br#"..."#
  if (!prevIsIdent && (ch === 'r' || (ch === 'b' && source[idx + 1] === 'r'))) {
    let cursor = ch === 'b' ? idx + 2 : idx + 1;
    let hashes = 0;
    while (source[cursor] === '#') {
      hashes += 1;
      cursor += 1;
    }
    if (source[cursor] === '"') {
      cursor += 1;
      while (cursor < source.length) {
        if (source[cursor] === '"') {
          let closeHashes = 0;
          while (closeHashes < hashes && source[cursor + 1 + closeHashes] === '#') {
            closeHashes += 1;
          }
          if (closeHashes === hashes) {
            return cursor + 1 + hashes;
          }
        }
        cursor += 1;
      }
      return source.length;
    }
  }

  // 普通字符串 "..." / b"..."
  if (ch === '"' || (!prevIsIdent && ch === 'b' && source[idx + 1] === '"')) {
    let cursor = ch === 'b' ? idx + 2 : idx + 1;
    let escaped = false;
    while (cursor < source.length) {
      const cur = source[cursor];
      if (escaped) {
        escaped = false;
      } else if (cur === '\\') {
        escaped = true;
      } else if (cur === '"') {
        return cursor + 1;
      }
      cursor += 1;
    }
    return source.length;
  }

  // 字节字符字面量 b'x' 或字符字面量 'x' / '\n' / '\x7f' / '\u{...}'
  if (!prevIsIdent && ch === 'b' && source[idx + 1] === "'") {
    const slice = source.slice(idx + 1, idx + 16);
    const charMatch = slice.match(/^'(?:\\(?:x[0-9a-fA-F]{2}|.)|[^'\\\n\r])'/);
    if (charMatch) {
      return idx + 1 + charMatch[0].length;
    }
  }
  if (ch === "'") {
    const slice = source.slice(idx, idx + 20);
    const charMatch = slice.match(/^'(?:\\(?:x[0-9a-fA-F]{2}|u\{[0-9a-fA-F_]+\}|.)|[^'\\\n\r])'/);
    if (charMatch) {
      return idx + charMatch[0].length;
    }
  }

  return -1;
}

/**
 * 从 '[' 开始匹配完整属性括号，返回对应的 ']' 下标。
 */
function findClosingBracket(source, openBracketIdx) {
  let depth = 0;
  let i = openBracketIdx;
  while (i < source.length) {
    const nextLiteral = skipRustStringOrChar(source, i);
    if (nextLiteral > i) {
      i = nextLiteral;
      continue;
    }
    if (source[i] === '/' && (source[i + 1] === '/' || source[i + 1] === '*')) {
      i = skipWhitespaceAndComments(source, i);
      continue;
    }
    if (source[i] === '[') {
      depth += 1;
    } else if (source[i] === ']') {
      depth -= 1;
      if (depth === 0) {
        return i;
      }
    }
    i += 1;
  }
  return source.length - 1;
}

/**
 * 从 '{' 开始匹配完整大括号块，返回包含 '{' 与 '}' 的源码切片。
 */
function extractBraceBlock(source, openBraceIdx) {
  let depth = 0;
  let i = openBraceIdx;
  while (i < source.length) {
    const nextLiteral = skipRustStringOrChar(source, i);
    if (nextLiteral > i) {
      i = nextLiteral;
      continue;
    }
    if (source[i] === '/' && (source[i + 1] === '/' || source[i + 1] === '*')) {
      i = skipWhitespaceAndComments(source, i);
      continue;
    }
    if (source[i] === '{') {
      depth += 1;
    } else if (source[i] === '}') {
      depth -= 1;
      if (depth === 0) {
        return source.slice(openBraceIdx, i + 1);
      }
    }
    i += 1;
  }
  return null;
}

/**
 * 跳过后续堆叠属性与注释，提取紧随其后的 Rust item 签名头并归一化空白。
 */
function extractFollowingItemSignature(source, afterCloseBracketIdx, isInnerAttr) {
  if (isInnerAttr) {
    return '<inner_attr>';
  }

  let i = afterCloseBracketIdx;
  while (i < source.length) {
    i = skipWhitespaceAndComments(source, i);
    if (source[i] === '#' && source[i + 1] === '[') {
      const closeIdx = findClosingBracket(source, i + 1);
      i = closeIdx + 1;
      continue;
    }
    break;
  }

  const parts = [];
  let parenDepth = 0;
  let bracketDepth = 0;
  let angleDepth = 0;

  while (i < source.length) {
    const nextLiteral = skipRustStringOrChar(source, i);
    if (nextLiteral > i) {
      parts.push(source.slice(i, nextLiteral));
      i = nextLiteral;
      continue;
    }
    if (source[i] === '/' && (source[i + 1] === '/' || source[i + 1] === '*')) {
      i = skipWhitespaceAndComments(source, i);
      parts.push(' ');
      continue;
    }

    const ch = source[i];
    const next = source[i + 1];

    if (ch === '-' && next === '>') {
      parts.push('->');
      i += 2;
      continue;
    }
    if (ch === '=' && next === '>') {
      if (parenDepth === 0 && bracketDepth === 0 && angleDepth === 0) {
        break;
      }
      parts.push('=>');
      i += 2;
      continue;
    }
    if ((ch === '<' || ch === '>' || ch === '=' || ch === '!') && next === '=') {
      parts.push(ch + next);
      i += 2;
      continue;
    }

    if (parenDepth === 0 && bracketDepth === 0 && angleDepth === 0) {
      if (ch === '{' || ch === ';' || ch === '=' || ch === ',') {
        break;
      }
    }

    if (ch === '(') {
      parenDepth += 1;
    } else if (ch === ')' && parenDepth > 0) {
      parenDepth -= 1;
    } else if (ch === '[') {
      bracketDepth += 1;
    } else if (ch === ']' && bracketDepth > 0) {
      bracketDepth -= 1;
    } else if (ch === '<') {
      angleDepth += 1;
    } else if (ch === '>' && angleDepth > 0) {
      angleDepth -= 1;
    }

    parts.push(ch);
    i += 1;
  }

  const normalized = parts.join('').replace(/\s+/g, ' ').trim();
  return normalized.length > 0 ? normalized : '<block>';
}

/**
 * 扫描单个 Rust 源文件中所有平台相关的 #[cfg(...)] / #[cfg_attr(...)] 分支条目（含 cfgExpr 与 item 签名）。
 */
function scanPlatformCfgsInSource(source) {
  const entries = [];
  let i = 0;

  while (i < source.length) {
    const nextLiteral = skipRustStringOrChar(source, i);
    if (nextLiteral > i) {
      i = nextLiteral;
      continue;
    }
    if (source[i] === '/' && (source[i + 1] === '/' || source[i + 1] === '*')) {
      i = skipWhitespaceAndComments(source, i);
      continue;
    }

    if (source[i] === '#') {
      const attrMatch = source.slice(i).match(/^#(!?)\[\s*(cfg(?:_attr)?\s*\()/);
      if (attrMatch) {
        const isInnerAttr = attrMatch[1] === '!';
        const openBracketIdx = i + 1 + attrMatch[1].length;
        const closeBracketIdx = findClosingBracket(source, openBracketIdx);
        const cfgStartIdx = i + attrMatch[0].indexOf('cfg');
        const parenStartIdx = i + attrMatch[0].length - 1;

        let depth = 0;
        let cursor = parenStartIdx;
        while (cursor <= closeBracketIdx) {
          const nextLit = skipRustStringOrChar(source, cursor);
          if (nextLit > cursor) {
            cursor = nextLit;
            continue;
          }
          if (source[cursor] === '(') {
            depth += 1;
          } else if (source[cursor] === ')') {
            depth -= 1;
            if (depth === 0) {
              cursor += 1;
              break;
            }
          }
          cursor += 1;
        }

        const fullExpr = source.slice(cfgStartIdx, cursor).replace(/\s+/g, ' ').trim();
        let predicate = fullExpr;
        if (fullExpr.startsWith('cfg_attr(')) {
          const inner = fullExpr.slice('cfg_attr('.length, -1);
          let innerDepth = 0;
          let innerInString = false;
          let innerEscaped = false;
          let commaIdx = -1;
          for (let k = 0; k < inner.length; k += 1) {
            const ch = inner[k];
            if (innerInString) {
              if (innerEscaped) {
                innerEscaped = false;
              } else if (ch === '\\') {
                innerEscaped = true;
              } else if (ch === '"') {
                innerInString = false;
              }
            } else if (ch === '"') {
              innerInString = true;
            } else if (ch === '(') {
              innerDepth += 1;
            } else if (ch === ')') {
              innerDepth -= 1;
            } else if (ch === ',' && innerDepth === 0) {
              commaIdx = k;
              break;
            }
          }
          predicate = commaIdx >= 0 ? inner.slice(0, commaIdx).trim() : inner.trim();
        }

        if (PLATFORM_CFG_KEYWORD_REGEX.test(predicate)) {
          const item = extractFollowingItemSignature(source, closeBracketIdx + 1, isInnerAttr);
          entries.push({ cfgExpr: fullExpr, item });
        }

        i = closeBracketIdx + 1;
        continue;
      }
    }

    i += 1;
  }

  return entries;
}

function makeTripleKey(file, cfgExpr, item) {
  return `${file}\u0000${cfgExpr}\u0000${item}`;
}

function formatTripleKey(key) {
  const [file, cfgExpr, item] = key.split('\u0000');
  return `(${file}, #[${cfgExpr}], ${item})`;
}

/**
 * 基于 (relativeFilePath, cfgExpr, enclosingItemOrSignature) 三元组多重集做双向差集校验。
 */
function validatePlatformCfgManifest(rustFiles) {
  const expectedCounts = new Map();
  for (const entry of REGISTERED_PLATFORM_CFG_MANIFEST) {
    const key = makeTripleKey(entry.file, entry.cfgExpr, entry.item);
    expectedCounts.set(key, (expectedCounts.get(key) ?? 0) + 1);
  }

  const actualCounts = new Map();
  for (const [relPath, source] of rustFiles.entries()) {
    const entries = scanPlatformCfgsInSource(source);
    for (const { cfgExpr, item } of entries) {
      const key = makeTripleKey(relPath, cfgExpr, item);
      actualCounts.set(key, (actualCounts.get(key) ?? 0) + 1);
    }
  }

  // 1. actual \ expected：任何未登记或超额出现的平台分支三元组直接失败
  for (const [key, actualCount] of actualCounts.entries()) {
    const expectedCount = expectedCounts.get(key) ?? 0;
    if (actualCount > expectedCount) {
      throw new Error(
        `Unregistered or unexpected platform #[cfg] triple ${formatTripleKey(key)} (expected ${expectedCount}, got ${actualCount})`,
      );
    }
  }

  // 2. expected \ actual：任何已登记平台分支三元组缺失或数量不足直接失败
  for (const [key, expectedCount] of expectedCounts.entries()) {
    const actualCount = actualCounts.get(key) ?? 0;
    if (actualCount < expectedCount) {
      throw new Error(
        `Missing registered platform #[cfg] triple ${formatTripleKey(key)} (expected ${expectedCount}, got ${actualCount})`,
      );
    }
  }
}

/**
 * 提取指定 target_os 条件块中紧随其后的 pub mod os_adapter { ... } 源码块。
 */
function extractOsAdapterBlock(source, targetOs) {
  const cfgRegex = new RegExp(
    `#\\[cfg\\(target_os\\s*=\\s*"${targetOs}"\\)\\](?:\\s*\\/\\/[^\\n]*)*\\s*(?:pub\\s+)?mod\\s+os_adapter\\s*\\{`,
    'g',
  );
  const match = cfgRegex.exec(source);
  if (!match) {
    return null;
  }

  const openBraceIndex = match.index + match[0].length - 1;
  return extractBraceBlock(source, openBraceIndex);
}

/**
 * 校验 platform.rs 分支覆盖、零匹配保护、三端 os_adapter 签名一致性及 Windows creation_flags 生产链路。
 */
function validatePlatformSource(source) {
  if (source.trim().length === 0) {
    throw new Error(`Platform module is empty: ${platformRsPath}`);
  }

  const anchorCounts = new Map();
  for (const anchor of REQUIRED_ANCHORS) {
    const matches = source.match(anchor.pattern);
    const count = matches ? matches.length : 0;
    if (count === 0) {
      throw new Error(`Zero matches for required branch anchor: ${anchor.label}`);
    }
    anchorCounts.set(anchor.label, count);
  }

  const targetOses = ['windows', 'macos', 'linux'];
  const normalizedSignatures = new Map();

  for (const targetOs of targetOses) {
    const block = extractOsAdapterBlock(source, targetOs);
    if (!block) {
      throw new Error(
        `Could not locate #[cfg(target_os = "${targetOs}")] pub mod os_adapter { ... } in platform.rs`,
      );
    }

    const hasStruct = /\bpub\s+struct\s+CurrentOsAdapter\b/.test(block);
    const hasImpl = /\bimpl\s+(?:super::)?PlatformOsAdapter\s+for\s+CurrentOsAdapter\b/.test(block);
    const targetFnMatch = block.match(/fn\s+target\s*\(\s*\)\s*->\s*(?:super::)?PlatformTarget\b/);
    const configureFnMatch = block.match(
      /fn\s+configure_command\s*<\s*([A-Za-z_][A-Za-z0-9_]*)\s*:\s*([^>]+)>\s*\(([^)]*)\)\s*(?:->\s*([^\{;]+))?\s*\{/,
    );

    if (!hasStruct || !hasImpl || !targetFnMatch || !configureFnMatch) {
      throw new Error(
        `os_adapter for target_os="${targetOs}" is missing CurrentOsAdapter or generic PlatformOsAdapter methods`,
      );
    }

    const configureOpenBraceIdx = configureFnMatch.index + configureFnMatch[0].length - 1;
    const configureBody = extractBraceBlock(block, configureOpenBraceIdx);
    if (!configureBody) {
      throw new Error(`Failed to extract configure_command body for target_os="${targetOs}"`);
    }

    const genericParam = configureFnMatch[1].trim();
    const genericBound = configureFnMatch[2].replace(/\s+/g, ' ').trim();
    const normalizedParamList = configureFnMatch[3]
      .split(',')
      .map((param) => param.trim())
      .filter((param) => param.length > 0)
      .map((param) =>
        param
          .replace(/^(?:mut\s+)?[A-Za-z_][A-Za-z0-9_]*\s*:\s*/, '')
          .replace(/\s+/g, ' ')
          .replace(new RegExp(`\\b${genericParam}\\b`, 'g'), 'C')
          .replace(/\bsuper::ProcessPolicy\b/g, 'ProcessPolicy')
          .trim(),
      );
    const normalizedReturn = configureFnMatch[4]
      ? ` -> ${configureFnMatch[4].replace(/\s+/g, ' ').trim()}`
      : '';
    const normalizedSignature = `<C: ${genericBound}>(${normalizedParamList.join(', ')})${normalizedReturn}`;

    if (
      genericBound !== 'ProcessCommandAdapter' ||
      normalizedParamList.length !== 2 ||
      normalizedParamList[0] !== '&mut C' ||
      normalizedParamList[1] !== '&ProcessPolicy' ||
      normalizedReturn !== ''
    ) {
      throw new Error(
        `Unexpected configure_command signature in target_os="${targetOs}": ${normalizedSignature}`,
      );
    }

    if (targetOs === 'windows') {
      if (!/\bapply_windows_os_policy(?:_to)?\s*\(/.test(configureBody)) {
        throw new Error(
          'Windows os_adapter::CurrentOsAdapter::configure_command must invoke apply_windows_os_policy_to / apply_windows_os_policy',
        );
      }

      const setStdFlagsMatch = block.match(
        /fn\s+set_std_creation_flags\s*\([^)]*\)\s*\{/,
      );
      if (!setStdFlagsMatch) {
        throw new Error('Windows os_adapter is missing set_std_creation_flags');
      }
      const setStdFlagsBody = extractBraceBlock(
        block,
        setStdFlagsMatch.index + setStdFlagsMatch[0].length - 1,
      );
      if (!setStdFlagsBody || !/\bcmd\.creation_flags\s*\(\s*flags\s*\)/.test(setStdFlagsBody)) {
        throw new Error(
          'Windows os_adapter::set_std_creation_flags must invoke cmd.creation_flags(flags)',
        );
      }
    }

    normalizedSignatures.set(targetOs, normalizedSignature);
  }

  const uniqueSignatures = new Set(normalizedSignatures.values());
  if (uniqueSignatures.size !== 1) {
    throw new Error(
      `os_adapter configure_command signatures diverge across OS branches: ${JSON.stringify(
        Object.fromEntries(normalizedSignatures),
      )}`,
    );
  }

  const applyToMatch = source.match(
    /pub\s+fn\s+apply_windows_os_policy_to\s*<[^>]+>\s*\([^)]*\)\s*\{/,
  );
  const applyToBody = applyToMatch
    ? extractBraceBlock(source, applyToMatch.index + applyToMatch[0].length - 1)
    : null;
  if (!applyToBody || !/\.set_windows_creation_flags\s*\(/.test(applyToBody)) {
    throw new Error('apply_windows_os_policy_to must invoke target.set_windows_creation_flags(...)');
  }

  const applyCompatMatch = source.match(
    /pub\s+fn\s+apply_windows_os_policy\s*<[^>]+>\s*\([^)]*\)\s*\{/,
  );
  const applyCompatBody = applyCompatMatch
    ? extractBraceBlock(source, applyCompatMatch.index + applyCompatMatch[0].length - 1)
    : null;
  if (!applyCompatBody || !/\bapply_windows_os_policy_to\s*\(/.test(applyCompatBody)) {
    throw new Error('apply_windows_os_policy must delegate to apply_windows_os_policy_to(...)');
  }

  const stdSinkImplMatch = source.match(
    /impl\s+WindowsFlagsSink\s+for\s+std::process::Command\s*\{/,
  );
  const stdSinkImplBody = stdSinkImplMatch
    ? extractBraceBlock(source, stdSinkImplMatch.index + stdSinkImplMatch[0].length - 1)
    : null;
  if (!stdSinkImplBody || !/\bos_adapter::set_std_creation_flags\s*\(/.test(stdSinkImplBody)) {
    throw new Error(
      'impl WindowsFlagsSink for std::process::Command must invoke os_adapter::set_std_creation_flags(...)',
    );
  }

  if (!/PlatformTarget::Windows\s*=>\s*Some\(CREATE_NO_WINDOW\)/.test(source)) {
    throw new Error('build_git_command_spec must assign Some(CREATE_NO_WINDOW) for Windows');
  }

  return anchorCounts;
}

/**
 * 查询本机 rustup 已安装的编译目标列表。
 */
function queryInstalledTargets() {
  const result = spawnSync('rustup', ['target', 'list', '--installed'], {
    cwd: tauriDir,
    encoding: 'utf8',
  });

  if (result.error || result.status !== 0) {
    const reason = result.error ? result.error.message : result.stderr?.trim();
    console.warn(
      `[check-platform-branches] WARN: rustup unavailable or failed (${reason}); treating installed target matrix as empty.`,
    );
    return new Set();
  }

  const lines = result.stdout
    .split(/\r?\n/)
    .map((line) => line.trim())
    .filter((line) => line.length > 0);
  return new Set(lines);
}

/**
 * 对本机已安装的目标三元组执行原生 cargo check --all-targets。
 */
function checkInstalledNativeTargets(nativeTargets) {
  if (nativeTargets.length === 0) {
    console.log(
      '[check-platform-branches] Step 3: No matrix targets installed for native cargo check.',
    );
    return;
  }

  const cargoCheck = spawnSync('cargo', ['--version'], {
    cwd: tauriDir,
    encoding: 'utf8',
  });
  if (cargoCheck.error || cargoCheck.status !== 0) {
    fail(
      `cargo is not available to check installed target(s) ${nativeTargets.join(', ')}: ${
        cargoCheck.error?.message ?? cargoCheck.stderr
      }`,
    );
  }

  const hasLockfile = fs.existsSync(cargoLockPath);
  console.log(
    `[check-platform-branches] Step 3: Running cargo check for installed targets (${nativeTargets.join(', ')})...`,
  );

  for (const triple of nativeTargets) {
    const args = ['check', '--all-targets', '--target', triple];
    if (hasLockfile) {
      args.push('--locked');
    }

    const res = spawnSync('cargo', args, {
      cwd: tauriDir,
      encoding: 'utf8',
    });

    if (res.error || res.status !== 0) {
      console.error(res.stdout || '');
      console.error(res.stderr || '');
      fail(`cargo ${args.join(' ')} failed for target ${triple}`);
    }
    console.log(`  - [NATIVE_CHECKED] ${triple}: OK`);
  }
}

/**
 * 使用指定 platform.rs 路径在隔离临时目录编译并执行同源双端适配器测试。
 * 注意：WindowsAdapterShim 直接调用生产函数 apply_windows_os_policy_to(cmd, policy)，
 * 不得在测试桩中重写任何 env 或 creation_flags 逻辑。
 */
function executeSameSourceDualAdapterHarness(targetPlatformRsPath) {
  const escapedPlatformPath = targetPlatformRsPath.replace(/\\/g, '\\\\');
  const harnessSource = `#![allow(dead_code)]

#[path = "${escapedPlatformPath}"]
mod platform;

use platform::{
    apply_platform_process_flags, apply_platform_process_flags_with_adapter,
    apply_posix_os_policy, apply_windows_os_policy, apply_windows_os_policy_to,
    build_git_command_spec, build_std_command, configure_command_with_adapter,
    default_git_program, format_display_path, normalize_os_path, normalize_text, restore_text,
    AuthMode, CancellationPolicy, GitRawPath, LineEnding, PathResolutionMode, PlatformOsAdapter,
    PlatformTarget, ProcessCommandAdapter, ProcessPolicy, RecordingCommandAdapter,
    WindowsFlagsSink, CREATE_NO_WINDOW,
};

struct WindowsAdapterShim;
impl PlatformOsAdapter for WindowsAdapterShim {
    fn target() -> PlatformTarget {
        PlatformTarget::Windows
    }

    fn configure_command<C: ProcessCommandAdapter>(cmd: &mut C, policy: &ProcessPolicy) {
        apply_windows_os_policy_to(cmd, policy);
    }
}

struct MacOsAdapterShim;
impl PlatformOsAdapter for MacOsAdapterShim {
    fn target() -> PlatformTarget {
        PlatformTarget::MacOs
    }

    fn configure_command<C: ProcessCommandAdapter>(cmd: &mut C, policy: &ProcessPolicy) {
        apply_posix_os_policy(cmd, policy);
    }
}

struct LinuxAdapterShim;
impl PlatformOsAdapter for LinuxAdapterShim {
    fn target() -> PlatformTarget {
        PlatformTarget::Linux
    }

    fn configure_command<C: ProcessCommandAdapter>(cmd: &mut C, policy: &ProcessPolicy) {
        apply_posix_os_policy(cmd, policy);
    }
}

#[test]
fn dual_adapter_same_source_production_pipeline() {
    assert_eq!(default_git_program(PlatformTarget::Windows), "git.exe");
    assert_eq!(default_git_program(PlatformTarget::MacOs), "git");
    assert_eq!(default_git_program(PlatformTarget::Linux), "git");

    // 1. Windows 后台非交互调用链：全量通过生产 configure_command_with_adapter 与 apply_windows_os_policy_to
    let win_bg = build_git_command_spec(
        PlatformTarget::Windows,
        None,
        &["status", "--porcelain=v2"],
        Some("C:\\\\repo"),
        AuthMode::BackgroundNonInteractive,
        PathResolutionMode::BuiltinFastPaths,
    );
    let win_rec: RecordingCommandAdapter =
        configure_command_with_adapter::<WindowsAdapterShim, RecordingCommandAdapter>(&win_bg);
    assert_eq!(win_rec.program, "git.exe");
    assert_eq!(win_rec.args, vec!["status", "--porcelain=v2"]);
    assert_eq!(win_rec.cwd.as_deref(), Some("C:\\\\repo"));
    assert_eq!(win_rec.creation_flags, Some(CREATE_NO_WINDOW));
    assert_eq!(win_rec.apply_count, 1);
    assert_eq!(win_bg.policy.cancellation, CancellationPolicy::ProcessTree);
    assert!(win_rec
        .env
        .iter()
        .any(|(k, v)| k == "GIT_TERMINAL_PROMPT" && v == "0"));
    assert!(win_rec
        .env
        .iter()
        .any(|(k, v)| k == "GCM_INTERACTIVE" && v == "never"));

    fn apply_sink_via_trait<T: WindowsFlagsSink>(sink: &mut T, policy: &ProcessPolicy) {
        apply_windows_os_policy_to(sink, policy);
    }

    let mut direct_sink = RecordingCommandAdapter::new_command("git.exe");
    apply_sink_via_trait(&mut direct_sink, &win_bg.policy);
    assert_eq!(direct_sink.creation_flags, Some(CREATE_NO_WINDOW));

    let mut std_win_cmd = std::process::Command::new("git.exe");
    apply_sink_via_trait(&mut std_win_cmd, &win_bg.policy);

    let mut compat_sink = RecordingCommandAdapter::new_command("git.exe");
    apply_windows_os_policy(&mut compat_sink, &win_bg.policy);
    assert_eq!(compat_sink.creation_flags, Some(CREATE_NO_WINDOW));

    // 2. macOS 后台非交互调用链：同样走生产 configure_command_with_adapter
    let mac_bg = build_git_command_spec(
        PlatformTarget::MacOs,
        None,
        &["fetch", "--prune"],
        Some("/tmp/repo"),
        AuthMode::BackgroundNonInteractive,
        PathResolutionMode::AsyncLoginShell,
    );
    let mac_rec: RecordingCommandAdapter =
        configure_command_with_adapter::<MacOsAdapterShim, RecordingCommandAdapter>(&mac_bg);
    assert_eq!(mac_rec.program, "git");
    assert_eq!(mac_rec.cwd.as_deref(), Some("/tmp/repo"));
    assert_eq!(mac_rec.creation_flags, None);
    assert_eq!(mac_rec.apply_count, 1);
    assert!(mac_rec
        .env
        .iter()
        .any(|(k, v)| k == "GIT_TERMINAL_PROMPT" && v == "0"));

    // 3. macOS 前台交互调用链：通过 apply_platform_process_flags_with_adapter 直接校验
    let mac_fg = build_git_command_spec(
        PlatformTarget::MacOs,
        None,
        &["push"],
        None,
        AuthMode::ForegroundInteractive,
        PathResolutionMode::AsyncLoginShell,
    );
    let mut mac_fg_rec = RecordingCommandAdapter::new_command(&mac_fg.program);
    apply_platform_process_flags_with_adapter::<MacOsAdapterShim, RecordingCommandAdapter>(
        &mut mac_fg_rec,
        &mac_fg.policy,
    );
    assert_eq!(mac_fg_rec.apply_count, 1);
    assert!(mac_fg_rec.env.is_empty());
    assert_eq!(mac_fg_rec.creation_flags, None);

    // 4. Linux 调用链
    let linux_fg = build_git_command_spec(
        PlatformTarget::Linux,
        None,
        &["status"],
        None,
        AuthMode::ForegroundInteractive,
        PathResolutionMode::BuiltinFastPaths,
    );
    let linux_rec: RecordingCommandAdapter =
        configure_command_with_adapter::<LinuxAdapterShim, RecordingCommandAdapter>(&linux_fg);
    assert_eq!(linux_rec.apply_count, 1);

    // 5. 当前宿主真实 os_adapter + std::process::Command 同源链路
    let host_target = platform::os_adapter::CurrentOsAdapter::target();
    let host_spec = build_git_command_spec(
        host_target,
        None,
        &["--version"],
        None,
        AuthMode::BackgroundNonInteractive,
        PathResolutionMode::BuiltinFastPaths,
    );
    let mut host_rec = RecordingCommandAdapter::new_command(&host_spec.program);
    apply_platform_process_flags(&mut host_rec, &host_spec.policy);
    assert_eq!(host_rec.apply_count, 1);
    assert_eq!(host_rec.creation_flags, host_spec.policy.creation_flags);

    let std_cmd = build_std_command(&host_spec);
    assert!(std_cmd.get_envs().any(|(k, v)| {
        k == std::ffi::OsStr::new("GIT_TERMINAL_PROMPT")
            && v == Some(std::ffi::OsStr::new("0"))
    }));

    // 6. 混合换行与 Windows 扩展盘根 / 扩展 UNC 共享根 / GitRawPath 双端契约
    let mixed_norm = normalize_text("a\\r\\nb\\nc");
    assert_eq!(mixed_norm.line_ending, LineEnding::Mixed);
    assert!(!mixed_norm.has_trailing_newline);
    assert_eq!(restore_text(&mixed_norm), "a\\r\\nb\\nc");

    let win_ext_root = normalize_os_path("\\\\\\\\?\\\\C:\\\\", PlatformTarget::Windows);
    assert_eq!(win_ext_root.git_path, "//?/C:/");
    assert_eq!(win_ext_root.display_path, "\\\\\\\\?\\\\C:\\\\");

    let win_ext_unc_root =
        normalize_os_path("\\\\\\\\?\\\\UNC\\\\fileserver\\\\share\\\\", PlatformTarget::Windows);
    assert_eq!(win_ext_unc_root.git_path, "//?/UNC/fileserver/share/");
    assert_eq!(
        win_ext_unc_root.display_path,
        "\\\\\\\\?\\\\UNC\\\\fileserver\\\\share\\\\"
    );

    let win_ext_unc_slash =
        normalize_os_path("//?/UNC/fileserver/share/", PlatformTarget::Windows);
    assert_eq!(win_ext_unc_slash.git_path, "//?/UNC/fileserver/share/");
    assert_eq!(
        win_ext_unc_slash.display_path,
        "\\\\\\\\?\\\\UNC\\\\fileserver\\\\share\\\\"
    );

    let win_ext_unc_sub = normalize_os_path(
        "\\\\\\\\?\\\\UNC\\\\fileserver\\\\share\\\\dir\\\\",
        PlatformTarget::Windows,
    );
    assert_eq!(win_ext_unc_sub.git_path, "//?/UNC/fileserver/share/dir");

    let mac_path = normalize_os_path("docs/file\\\\with\\\\backslash.txt", PlatformTarget::MacOs);
    assert_eq!(mac_path.git_path, "docs/file\\\\with\\\\backslash.txt");
    assert_eq!(
        format_display_path(&mac_path.git_path, PlatformTarget::MacOs),
        "docs/file\\\\with\\\\backslash.txt"
    );

    assert_ne!(
        GitRawPath::from_git_str("a\\\\b"),
        GitRawPath::from_git_str("a/b")
    );
}
`;

  const tempDir = fs.mkdtempSync(path.join(os.tmpdir(), 'turret-platform-check-'));
  try {
    const harnessRs = path.join(tempDir, 'harness.rs');
    const harnessBin = path.join(
      tempDir,
      process.platform === 'win32' ? 'harness.exe' : 'harness',
    );
    fs.writeFileSync(harnessRs, harnessSource, 'utf8');

    const compileRes = spawnSync(
      'rustc',
      [
        '--edition',
        '2021',
        '--cfg',
        'platform_branch_harness',
        '--test',
        harnessRs,
        '-o',
        harnessBin,
      ],
      {
        cwd: tempDir,
        encoding: 'utf8',
      },
    );

    if (compileRes.error || compileRes.status !== 0) {
      return {
        ok: false,
        stage: 'compile',
        output: `${compileRes.stdout || ''}\n${compileRes.stderr || ''}`.trim(),
      };
    }

    const runRes = spawnSync(harnessBin, ['--nocapture'], {
      cwd: tempDir,
      encoding: 'utf8',
    });

    if (runRes.error || runRes.status !== 0) {
      return {
        ok: false,
        stage: 'run',
        output: `${runRes.stdout || ''}\n${runRes.stderr || ''}`.trim(),
      };
    }

    return {
      ok: true,
      output: runRes.stdout.trim(),
    };
  } finally {
    fs.rmSync(tempDir, { recursive: true, force: true });
  }
}

/**
 * Step 4: 对宿主缺失的目标 SDK，运行同源 platform.rs + 生产策略调用链替代编译校验。
 */
function runDualAdapterStaticHarness(missingTargets) {
  if (missingTargets.length === 0) {
    console.log(
      '[check-platform-branches] Step 4: All matrix targets checked natively; dual-adapter fallback skipped.',
    );
    return;
  }

  const rustcVersion = spawnSync('rustc', ['--version'], {
    cwd: repoRoot,
    encoding: 'utf8',
  });
  if (rustcVersion.error || rustcVersion.status !== 0) {
    fail(
      `rustc is required to run the same-source dual-adapter static check for missing targets (${missingTargets.join(
        ', ',
      )}): ${rustcVersion.error?.message ?? rustcVersion.stderr}`,
    );
  }

  console.log(
    `[check-platform-branches] Step 4: Running same-source dual-adapter harness via rustc (${rustcVersion.stdout.trim()}) for missing targets (${missingTargets.join(
      ', ',
    )})...`,
  );

  const res = executeSameSourceDualAdapterHarness(platformRsPath);
  if (!res.ok) {
    console.error(res.output);
    fail(`Same-source dual-adapter harness failed at ${res.stage}`);
  }

  console.log(res.output);
  for (const triple of missingTargets) {
    console.log(
      `  - [STATIC_DUAL_ADAPTER_VERIFIED | SDK_LINKING=DEFERRED_CROSS_HOST] ${triple}: OK`,
    );
  }
}

function assertMutated(original, mutated, label) {
  if (mutated === original) {
    throw new Error(`Fault-injection setup "${label}" did not mutate target source`);
  }
}

/**
 * Step 5: 内置故障注入自检，确保任何生产策略断线、删除 cmd.creation_flags 或等量替换未登记分支必失败。
 */
function runFaultInjectionSelfChecks(rustFiles, platformSource) {
  console.log('[check-platform-branches] Step 5: Running fault-injection self-checks...');

  // 故障注入 A1：源码校验拦截删掉 Windows CREATE_NO_WINDOW 分配
  const mutatedNoFlags = platformSource.replace(
    'PlatformTarget::Windows => Some(CREATE_NO_WINDOW),',
    'PlatformTarget::Windows => None,',
  );
  assertMutated(platformSource, mutatedNoFlags, 'A1');
  let caughtA1 = false;
  try {
    validatePlatformSource(mutatedNoFlags);
  } catch {
    caughtA1 = true;
  }
  if (!caughtA1) {
    throw new Error(
      'Fault-injection A1 failed: validatePlatformSource did not reject missing Windows CREATE_NO_WINDOW',
    );
  }

  // 故障注入 A2：替代编译 harness 实跑拦截删掉共享 apply_windows_os_policy_to 内的 set_windows_creation_flags
  const tempFaultDir = fs.mkdtempSync(path.join(os.tmpdir(), 'turret-fault-a2-'));
  try {
    const mutatedPlatformPath = path.join(tempFaultDir, 'platform.rs');
    const mutatedPolicy = platformSource.replace(
      'target.set_windows_creation_flags(flags);',
      'let _ = flags;',
    );
    assertMutated(platformSource, mutatedPolicy, 'A2');
    // platform.rs 的子模块位于同级 platform/ 目录，按原样装配到临时故障目录以保证真实编译
    const sourcePlatformDir = path.join(path.dirname(platformRsPath), 'platform');
    if (fs.existsSync(sourcePlatformDir)) {
      fs.cpSync(sourcePlatformDir, path.join(tempFaultDir, 'platform'), { recursive: true });
    }
    fs.writeFileSync(mutatedPlatformPath, mutatedPolicy, 'utf8');
    const harnessRes = executeSameSourceDualAdapterHarness(mutatedPlatformPath);
    if (harnessRes.ok) {
      throw new Error(
        'Fault-injection A2 failed: dual-adapter harness passed even when apply_windows_os_policy_to skipped set_windows_creation_flags!',
      );
    }
    if (harnessRes.stage !== 'run') {
      throw new Error(
        `Fault-injection A2 failed: mutated platform must compile and fail at runtime via expected assertion, got ${harnessRes.stage}: ${harnessRes.output}`,
      );
    }
    if (
      !harnessRes.output.includes(
        'test dual_adapter_same_source_production_pipeline ... FAILED',
      )
    ) {
      throw new Error(
        `Fault-injection A2 failed: runtime failure was not the expected dual-adapter assertion: ${harnessRes.output}`,
      );
    }
  } finally {
    fs.rmSync(tempFaultDir, { recursive: true, force: true });
  }

  // 故障注入 A3：删除生产分支 #[cfg(target_os = "windows")] pub mod os_adapter 中 apply_windows_os_policy_to 调用
  const winOsAdapterBlock = extractOsAdapterBlock(platformSource, 'windows');
  if (!winOsAdapterBlock) {
    throw new Error('Fault-injection A3 setup failed: missing Windows os_adapter block');
  }
  const mutatedWinBlockNoCall = winOsAdapterBlock.replace(
    'apply_windows_os_policy_to(cmd, policy);',
    'let _ = (cmd, policy);',
  );
  assertMutated(winOsAdapterBlock, mutatedWinBlockNoCall, 'A3-block');
  const mutatedWinAdapterNoPolicyCall = platformSource.replace(
    winOsAdapterBlock,
    mutatedWinBlockNoCall,
  );
  assertMutated(platformSource, mutatedWinAdapterNoPolicyCall, 'A3');
  let caughtA3 = false;
  try {
    validatePlatformSource(mutatedWinAdapterNoPolicyCall);
  } catch {
    caughtA3 = true;
  }
  if (!caughtA3) {
    throw new Error(
      'Fault-injection A3 failed: validatePlatformSource did not reject deleted apply_windows_os_policy_to call in Windows os_adapter',
    );
  }

  // 故障注入 A4：删除生产 cmd.creation_flags(flags) 调用
  const mutatedNoCreationFlags = platformSource.replace(
    'cmd.creation_flags(flags);',
    'let _ = (cmd, flags);',
  );
  assertMutated(platformSource, mutatedNoCreationFlags, 'A4');
  let caughtA4 = false;
  try {
    validatePlatformSource(mutatedNoCreationFlags);
  } catch {
    caughtA4 = true;
  }
  if (!caughtA4) {
    throw new Error(
      'Fault-injection A4 failed: validatePlatformSource did not reject deleted cmd.creation_flags(flags)',
    );
  }

  // 故障注入 B1：全仓扫描拦截新增未登记的 #[cfg(windows)] 分支
  const mutatedFilesB1 = new Map(rustFiles);
  const ipcSource = mutatedFilesB1.get('src-tauri/src/ipc.rs') ?? '';
  mutatedFilesB1.set(
    'src-tauri/src/ipc.rs',
    `${ipcSource}\n#[cfg(windows)]\nfn injected_unregistered_branch() {}\n`,
  );
  let caughtB1 = false;
  try {
    validatePlatformCfgManifest(mutatedFilesB1);
  } catch {
    caughtB1 = true;
  }
  if (!caughtB1) {
    throw new Error(
      'Fault-injection B1 failed: validatePlatformCfgManifest did not reject unregistered #[cfg(windows)] branch',
    );
  }

  // 故障注入 B2：保持 #[cfg] 数量不变，将已登记入口等量替换为未登记的新 #[cfg(windows)] 入口
  const mutatedPlatformEqualCount = platformSource.replace(
    '#[cfg(target_os = "windows")]\npub use os_adapter::CurrentOsAdapter as WindowsOsAdapter;',
    '#[cfg(windows)]\npub fn injected_unregistered_windows_entry() {}',
  );
  assertMutated(platformSource, mutatedPlatformEqualCount, 'B2');
  const mutatedFilesB2 = new Map(rustFiles);
  mutatedFilesB2.set('src-tauri/src/platform.rs', mutatedPlatformEqualCount);
  let caughtB2 = false;
  try {
    validatePlatformCfgManifest(mutatedFilesB2);
  } catch {
    caughtB2 = true;
  }
  if (!caughtB2) {
    throw new Error(
      'Fault-injection B2 failed: validatePlatformCfgManifest did not reject equal-count replacement with unregistered #[cfg(windows)] entry',
    );
  }

  console.log('  - Fault-injection A1/A2 (missing CREATE_NO_WINDOW / sink dispatch): caught as expected');
  console.log('  - Fault-injection A3 (deleted apply_windows_os_policy_to in Windows os_adapter): caught as expected');
  console.log('  - Fault-injection A4 (deleted production cmd.creation_flags(flags)): caught as expected');
  console.log('  - Fault-injection B1/B2 (added & equal-count replaced #[cfg(windows)] triple diff): caught as expected');
}

function main() {
  try {
    verifyPlatformIcons();

    if (!fs.existsSync(platformRsPath)) {
      throw new Error(`Missing required Rust platform module: ${platformRsPath}`);
    }
    const platformSource = fs.readFileSync(platformRsPath, 'utf8');

    console.log('[check-platform-branches] Step 1: Checking platform.rs branch anchors & signatures...');
    const anchorCounts = validatePlatformSource(platformSource);
    for (const [label, count] of anchorCounts.entries()) {
      console.log(`  - ${label}: ${count} match(es)`);
    }

    console.log('[check-platform-branches] Step 2: Verifying repository-wide #[cfg(...)] triple bidirectional diff...');
    const rustFiles = collectRustFiles();
    validatePlatformCfgManifest(rustFiles);
    console.log(
      `  - Scanned ${rustFiles.size} Rust file(s) under src-tauri/; ${REGISTERED_PLATFORM_CFG_MANIFEST.length} platform #[cfg] triple(s) parity OK`,
    );

    const installedTargets = queryInstalledTargets();
    const nativeTargets = TARGET_MATRIX.filter((triple) => installedTargets.has(triple));
    const missingTargets = TARGET_MATRIX.filter((triple) => !installedTargets.has(triple));

    checkInstalledNativeTargets(nativeTargets);
    runDualAdapterStaticHarness(missingTargets);
    runFaultInjectionSelfChecks(rustFiles, platformSource);

    console.log('[check-platform-branches] PASS: All platform icon, cfg triple diff, dual-adapter & fault-injection checks passed.');
  } catch (err) {
    fail(err instanceof Error ? err.message : String(err));
  }
}

main();
