#!/usr/bin/env node
// Turret 性能门禁入口脚本：10P 输出完整测量条件基线，其余未实现真实采样的正式阶段显式失败

import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const repoRoot = path.resolve(__dirname, '..');
const thresholdsFixturePath = path.join(
  repoRoot,
  'tests/fixtures/contracts/thresholds.json',
);

const VALID_STAGES = new Map([
  ['10P', { milestone: 'M1.0', mode: 'baseline' }],
  ['P10', { milestone: 'M1.0', mode: 'unimplemented' }],
  ['10I', { milestone: 'M1.0', mode: 'unimplemented' }],
  ['G-M1.0', { milestone: 'M1.0', mode: 'unimplemented' }],
  ['P11', { milestone: 'M1.1', mode: 'unimplemented' }],
  ['G-M1.1', { milestone: 'M1.1', mode: 'unimplemented' }],
  ['P12', { milestone: 'M1.2', mode: 'unimplemented' }],
  ['G-M1.2', { milestone: 'M1.2', mode: 'unimplemented' }],
  ['P20', { milestone: 'Milestone 2', mode: 'unimplemented' }],
  ['G-M2', { milestone: 'Milestone 2', mode: 'unimplemented' }],
  ['P30', { milestone: 'Milestone 3', mode: 'unimplemented' }],
  ['G-M3', { milestone: 'Milestone 3', mode: 'unimplemented' }],
]);

function fail(message) {
  console.error(`[perf] ERROR: ${message}`);
  process.exit(1);
}

function main() {
  const args = process.argv.slice(2);
  if (args.length !== 1) {
    fail(
      `Expected exactly 1 stage argument (e.g. "pnpm run perf 10P"), received ${args.length}: ${JSON.stringify(args)}`,
    );
  }

  const stage = args[0].trim();
  const entry = VALID_STAGES.get(stage);
  if (!entry) {
    fail(
      `Unknown or zero-match perf stage "${stage}". Valid stages: ${[...VALID_STAGES.keys()].join(', ')}`,
    );
  }

  if (entry.mode !== 'baseline') {
    fail(
      `Perf stage "${stage}" (${entry.milestone}) has not implemented real performance sampling yet; refusing zero-sampling fake green.`,
    );
  }

  const thresholds = JSON.parse(fs.readFileSync(thresholdsFixturePath, 'utf8'));

  const baselineReport = {
    stage,
    milestone: entry.milestone,
    status: 'BASELINE_FROZEN_ONLY',
    frozenHostBaseline: {
      machine: 'Mac Studio (arm64)',
      os: 'macOS 27.3 (26C62)',
      arch: 'arm64',
      power: 'AC (external power connected)',
      displayScale: '2x Retina 2560x1440 @ 60.00Hz (Primary 5120x2880)',
      webview: 'WebKit WebView',
      git: '2.54.0 (Apple Git-157)',
      node: 'v24.12.0',
      pnpm: '12.30.1',
      rustc: '1.100.1',
      displays: [
        'Primary: 2x Retina 2560x1440 @ 60.00Hz (Primary 5120x2880)',
        'Secondary: 1920x1200 @ 60.00Hz',
      ],
    },
    measurementConditions: {
      machine: 'Mac Studio (arm64)',
      power: 'AC (external power connected)',
      displayScale: '2x Retina 2560x1440 @ 60.00Hz (Primary 5120x2880)',
      webview: 'WebKit WebView',
      os: 'macOS 27.3 (26C62)',
      repoScale: '10,000+ commits, 500+ working tree changes',
      buildProfile: 'release (no debugger attached)',
      coldStartSamples: 20,
      warmOperationWarmup: 3,
      warmOperationSamples: 30,
      scrollDurationSeconds: 30,
      scrollRepeats: 3,
    },
    targets: {
      coldStartP95Ms: '< 500',
      externalRefreshP95Ms: '< 200',
      aiLocalPreprocessP95Ms: '< 50',
      idleMemoryP95Mb: '<= 150',
      frameBudget60HzP95Ms: '<= 18.33',
      frameMinFps60Hz: '>= 57',
    },
    diffThresholds: thresholds.diffThresholds,
  };

  console.log(JSON.stringify(baselineReport, null, 2));
}

main();
