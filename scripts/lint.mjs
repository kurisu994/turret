#!/usr/bin/env node
// Turret 独立静态规范检查脚本：禁止不安全类型强转、越层导入、调试残余与非法 Tauri 事件名

import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const repoRoot = path.resolve(__dirname, '..');

function collectFiles(dir, extensions) {
  const results = [];
  if (!fs.existsSync(dir)) {
    return results;
  }
  const walk = (current) => {
    for (const entry of fs.readdirSync(current, { withFileTypes: true })) {
      if (entry.name === 'node_modules' || entry.name === 'dist') {
        continue;
      }
      const fullPath = path.join(current, entry.name);
      if (entry.isDirectory()) {
        walk(fullPath);
      } else if (entry.isFile() && extensions.some((ext) => entry.name.endsWith(ext))) {
        results.push(fullPath);
      }
    }
  };
  walk(dir);
  return results;
}

function toPosixRelative(file) {
  return path.relative(repoRoot, file).split(path.sep).join('/');
}

function main() {
  const violations = [];
  const srcFiles = collectFiles(path.join(repoRoot, 'src'), ['.ts', '.js', '.svelte']);
  const testFiles = collectFiles(path.join(repoRoot, 'tests'), ['.ts', '.js']);

  // 1. 禁止 src 与 tests 中使用 `as unknown as` 不安全双重断言
  for (const file of [...srcFiles, ...testFiles]) {
    const rel = toPosixRelative(file);
    const content = fs.readFileSync(file, 'utf8');
    const lines = content.split(/\r?\n/);
    lines.forEach((line, idx) => {
      if (/\bas\s+unknown\s+as\b/.test(line)) {
        violations.push(`${rel}:${idx + 1}: Forbidden unsafe double assertion "as unknown as"`);
      }
    });
  }

  // 2. 禁止 src/ 生产代码出现 console.log / console.debug / @ts-ignore / @ts-nocheck
  for (const file of srcFiles) {
    const rel = toPosixRelative(file);
    const content = fs.readFileSync(file, 'utf8');
    const lines = content.split(/\r?\n/);
    lines.forEach((line, idx) => {
      if (/\bconsole\.(?:log|debug)\s*\(/.test(line)) {
        violations.push(`${rel}:${idx + 1}: Forbidden debug console call in production code`);
      }
      if (/@ts-(?:ignore|nocheck)\b/.test(line)) {
        violations.push(`${rel}:${idx + 1}: Forbidden TypeScript suppression directive`);
      }
    });

    // 3. 跨层导入约束：仅 src/lib/ipc.ts 允许直接导入 @tauri-apps/api
    if (rel !== 'src/lib/ipc.ts' && /@tauri-apps\/api/.test(content)) {
      violations.push(
        `${rel}: Cross-layer import violation — only src/lib/ipc.ts may import @tauri-apps/api/*`,
      );
    }
  }

  // 4. 校验 src/lib/actions.ts 中不存在包含 '.' 的 Tauri eventId
  const actionsPath = path.join(repoRoot, 'src/lib/actions.ts');
  const actionsContent = fs.readFileSync(actionsPath, 'utf8');
  for (const match of actionsContent.matchAll(/eventId:\s*'([^']+)'/g)) {
    const eventId = match[1];
    if (eventId.includes('.') || !/^[A-Za-z0-9\-/:_]+$/.test(eventId)) {
      violations.push(`src/lib/actions.ts: Illegal Tauri 2.13.1 eventId "${eventId}"`);
    }
  }

  if (violations.length > 0) {
    console.error('[lint] FAIL: Static lint checks found violations:');
    for (const v of violations) {
      console.error(`  - ${v}`);
    }
    process.exit(1);
  }

  console.log(
    `[lint] PASS: Checked ${srcFiles.length} src file(s) and ${testFiles.length} test file(s); 0 violations.`,
  );
}

main();
