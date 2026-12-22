// P10 性能基线预算、统计聚合、退化门禁（含故障注入自检）与本地可测子项预检模块

import fs from 'node:fs';
import path from 'node:path';
import { performance } from 'node:perf_hooks';
import { fileURLToPath } from 'node:url';
import { DEFAULT_DIFF_THRESHOLDS, type DiffThresholds } from '$lib/ipc';
import {
  countUnicodeScalars,
  generateRepoFiles,
  generateThresholdDiffSamples,
} from './support/seed';

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const REPO_ROOT = path.resolve(__dirname, '../..');
const THRESHOLDS_FIXTURE_PATH = path.join(
  REPO_ROOT,
  'tests/fixtures/contracts/thresholds.json',
);

/** P10 冻结性能目标预算与退化门槛常量 */
export const P10_TARGETS = Object.freeze({
  /** 冷启动首屏可用 p95 严格小于 500ms */
  coldStartP95Ms: 500,
  /** 外部 Git 操作后的自动刷新 p95 严格小于 200ms */
  externalRefreshP95Ms: 200,
  /** AI Commit 本地预处理（Index 提取与预算裁剪）p95 严格小于 50ms */
  aiLocalPreprocessP95Ms: 50,
  /** AI 流式首个可显示文本到达至下一绘制帧渲染耗时上限（60Hz 单帧预算 <= 18.33ms） */
  aiFirstVisibleTextFrameMaxMs: 18.33,
  /** 闲置常驻内存（RSS，静置 60s 后采 30 次）p95 不超过 150MB */
  idleMemoryMaxMb: 150,
  /** 60Hz 显示器大文件/长列表滚动帧时间预算 p95 不超过 18.33ms */
  frameBudget60HzMaxMs: 18.33,
  /** 60Hz 显示器滚动最低维持帧率不低于 57fps */
  frameMinFps60Hz: 57,
  /** 相对冻结基线允许的最大性能退化比例（> 10% 触发门禁失败） */
  maxRegressionRatio: 0.1,
} as const);

/** P10 正式 release 桌面宿主测量条件冻结常量（与 scripts/perf.mjs 对齐） */
export const P10_RELEASE_HOST_CONDITIONS = Object.freeze({
  buildProfile: 'release (no debugger attached)',
  repoScale: '10,000+ commits, 500+ working tree changes',
  coldStartSamples: 20,
  warmOperationWarmup: 3,
  warmOperationSamples: 30,
  scrollDurationSeconds: 30,
  scrollRepeats: 3,
  displayTargetHz: 60,
} as const);

/** 默认 AI 上下文本地预处理字符预算（按 Unicode 标量值计数） */
export const DEFAULT_LOCAL_AI_PREPROCESS_CHAR_BUDGET = 12_000;

/** 延迟样本统计摘要 */
export interface LatencySummary {
  sampleCount: number;
  minMs: number;
  p50Ms: number;
  p95Ms: number;
  maxMs: number;
  meanMs: number;
}

/** P10 指标名称联合类型（覆盖冷启动、外部刷新、AI 本地处理、首帧可显示文本、空闲内存与 60Hz 帧预算全量必测指标） */
export type P10MetricName =
  | 'coldStartP95Ms'
  | 'externalRefreshP95Ms'
  | 'aiLocalPreprocessP95Ms'
  | 'aiFirstVisibleTextFrameMs'
  | 'idleMemoryP95Mb'
  | 'frameBudget60HzP95Ms'
  | 'frameMinFps60Hz';

/** P10 评估模式：严格区分「首次建立基线」与「历史基线 10% 回归门禁」 */
export type P10EvaluationMode = 'initial_baseline' | 'regression_gate';

/** P10 门禁诚实状态枚举（严禁缺指标或无历史基线时造假绿） */
export type P10GateStatus =
  | 'PASSED_REGRESSION_GATE'
  | 'INITIAL_BASELINE_ESTABLISHED'
  | 'FAILED_MISSING_REQUIRED_METRICS'
  | 'FAILED_MISSING_HISTORY_BASELINE'
  | 'FAILED_BUDGET_OR_REGRESSION'
  | 'FAILED_INVALID_CONFIG';

/** P10 指标快照（可传入不完整子集，但门禁严格按全量必测清单核验，绝不接受子集空通过） */
export type P10MetricSnapshot = Partial<Record<P10MetricName, number>>;

/** 单个指标的预算规格描述 */
interface MetricBudgetSpec {
  readonly name: P10MetricName;
  readonly unit: 'ms' | 'mb' | 'fps';
  readonly higherIsBetter: boolean;
  /** 严格小于比较（如 < 500ms）为 true，小于等于 / 大于等于比较为 false */
  readonly strictBound: boolean;
  readonly budgetLimit: number;
}

const P10_METRIC_SPECS: Readonly<Record<P10MetricName, MetricBudgetSpec>> = {
  coldStartP95Ms: {
    name: 'coldStartP95Ms',
    unit: 'ms',
    higherIsBetter: false,
    strictBound: true,
    budgetLimit: P10_TARGETS.coldStartP95Ms,
  },
  externalRefreshP95Ms: {
    name: 'externalRefreshP95Ms',
    unit: 'ms',
    higherIsBetter: false,
    strictBound: true,
    budgetLimit: P10_TARGETS.externalRefreshP95Ms,
  },
  aiLocalPreprocessP95Ms: {
    name: 'aiLocalPreprocessP95Ms',
    unit: 'ms',
    higherIsBetter: false,
    strictBound: true,
    budgetLimit: P10_TARGETS.aiLocalPreprocessP95Ms,
  },
  aiFirstVisibleTextFrameMs: {
    name: 'aiFirstVisibleTextFrameMs',
    unit: 'ms',
    higherIsBetter: false,
    strictBound: false,
    budgetLimit: P10_TARGETS.aiFirstVisibleTextFrameMaxMs,
  },
  idleMemoryP95Mb: {
    name: 'idleMemoryP95Mb',
    unit: 'mb',
    higherIsBetter: false,
    strictBound: false,
    budgetLimit: P10_TARGETS.idleMemoryMaxMb,
  },
  frameBudget60HzP95Ms: {
    name: 'frameBudget60HzP95Ms',
    unit: 'ms',
    higherIsBetter: false,
    strictBound: false,
    budgetLimit: P10_TARGETS.frameBudget60HzMaxMs,
  },
  frameMinFps60Hz: {
    name: 'frameMinFps60Hz',
    unit: 'fps',
    higherIsBetter: true,
    strictBound: false,
    budgetLimit: P10_TARGETS.frameMinFps60Hz,
  },
};

/** P10 完整必测指标清单（任何正式基线建档或回归门禁均不得遗漏其中任一项） */
export const REQUIRED_P10_METRICS: readonly P10MetricName[] = Object.freeze([
  'coldStartP95Ms',
  'externalRefreshP95Ms',
  'aiLocalPreprocessP95Ms',
  'aiFirstVisibleTextFrameMs',
  'idleMemoryP95Mb',
  'frameBudget60HzP95Ms',
  'frameMinFps60Hz',
] as const);

/** 单项指标退化门禁评估结果 */
export interface RegressionMetricEvaluation {
  metric: P10MetricName;
  unit: 'ms' | 'mb' | 'fps';
  higherIsBetter: boolean;
  baselineValue: number | null;
  currentValue: number | null;
  budgetLimit: number;
  regressionRatio: number | null;
  exceededRegressionThreshold: boolean;
  exceededBudget: boolean;
  missingBaseline: boolean;
  missingCurrent: boolean;
  passed: boolean;
  reason: string | null;
}

/** P10 基线与回归门禁汇总报告 */
export interface RegressionGateReport {
  mode: P10EvaluationMode;
  status: P10GateStatus;
  passed: boolean;
  maxRegressionRatio: number;
  requiredMetrics: readonly P10MetricName[];
  evaluatedCount: number;
  missingBaselineMetrics: readonly P10MetricName[];
  missingCurrentMetrics: readonly P10MetricName[];
  results: readonly RegressionMetricEvaluation[];
  failedMetrics: readonly P10MetricName[];
  error: string | null;
}

/** 退化门禁故障注入自检结果 */
export interface RegressionGateFaultInjectionResult {
  passed: boolean;
  healthyControlPassed: boolean;
  degradedRejected: boolean;
  budgetViolationRejected: boolean;
  partialMetricFakeGreenRejected: boolean;
  missingBaselineHonestlyFlagged: boolean;
  initialBaselineModeVerified: boolean;
  detectedDegradedMetrics: readonly P10MetricName[];
  degradedReport: RegressionGateReport;
  healthyReport: RegressionGateReport;
  partialMetricReport: RegressionGateReport;
  missingBaselineReport: RegressionGateReport;
  initialBaselineReport: RegressionGateReport;
}

/** 单项本地预检或宿主待测指标状态 */
export type P10CheckStatus = 'PASSED' | 'FAILED' | 'REQUIRES_RELEASE_HOST';

/** 需要独立 release 桌面宿主测量的诚实占位条目 */
export interface ReleaseHostRequiredMetric {
  metric: P10MetricName;
  status: 'REQUIRES_RELEASE_HOST';
  targetDescription: string;
  requiredConditions: {
    buildProfile: string;
    repoScale: string;
    samplePlan: string;
  };
  reason: string;
}

/** Diff 阈值与分片预算本地校验摘要 */
export interface LocalDiffBudgetCheckSummary {
  status: 'PASSED' | 'FAILED';
  fixtureMatchesRuntimeThresholds: boolean;
  thresholds: DiffThresholds;
  overMaxLinesCount: number;
  overMaxBytesSize: number;
  overMaxLineCharsCount: number;
  chunkCountForOverLines: number;
  maxChunkLinesObserved: number;
  maxChunkBytesObserved: number;
  violations: readonly string[];
}

/** AI 本地文本截断/预算预处理微基准校验摘要 */
export interface LocalAiPreprocessCheckSummary {
  status: 'PASSED' | 'FAILED';
  charBudget: number;
  warmupCount: number;
  sampleCount: number;
  truncatedObserved: boolean;
  outputScalarCount: number;
  latency: LatencySummary;
  budgetP95LimitMs: number;
  withinBudget: boolean;
}

/** 本地可测 P10 预检执行配置 */
export interface LocalP10PreflightOptions {
  seed?: number;
  repoFileCount?: number;
  aiPreprocessWarmup?: number;
  aiPreprocessSamples?: number;
  aiCharBudget?: number;
}

/** 本地 P10 预检完整报告（绝不对未测量的 release 宿主指标造假绿） */
export interface LocalP10PreflightReport {
  stage: 'P10';
  seed: number;
  overallStatus: 'LOCAL_PREFLIGHT_PASSED_HOST_PENDING' | 'LOCAL_PREFLIGHT_FAILED';
  localChecksPassed: boolean;
  releaseHostMetricsPending: boolean;
  seededSummary: {
    fileCount: number;
    totalBytes: number;
    firstRelativePath: string | null;
    lastRelativePath: string | null;
  };
  diffBudgetCheck: LocalDiffBudgetCheckSummary;
  aiPreprocessCheck: LocalAiPreprocessCheckSummary;
  regressionGateSelfCheck: RegressionGateFaultInjectionResult;
  releaseHostRequiredMetrics: readonly ReleaseHostRequiredMetric[];
}

/**
 * 计算确定性分位数（采用标准 Nearest-Rank 法：`ceil((p / 100) * n) - 1`，不修改输入数组）。
 * 当样本为空、存在非有限值或 `percentile` 不在 `(0, 100]` 区间内时抛出明确错误。
 */
export function computePercentile(
  samples: readonly number[],
  percentile: number,
): number {
  if (samples.length === 0) {
    throw new Error('computePercentile 需要至少 1 个有效样本');
  }
  if (!Number.isFinite(percentile) || percentile <= 0 || percentile > 100) {
    throw new Error(
      `computePercentile 的 percentile 必须位于 (0, 100] 区间，实际为 ${String(percentile)}`,
    );
  }

  const sorted: number[] = [];
  for (let i = 0; i < samples.length; i += 1) {
    const value = samples[i];
    if (!Number.isFinite(value)) {
      throw new Error(`样本下标 ${i} 包含非有限数值: ${String(value)}`);
    }
    sorted.push(value);
  }
  sorted.sort((a, b) => a - b);

  const rankIndex = Math.min(
    sorted.length - 1,
    Math.max(0, Math.ceil((percentile / 100) * sorted.length) - 1),
  );
  return sorted[rankIndex];
}

/** 汇总一组耗时样本的确定性统计指标（min / p50 / p95 / max / mean / sampleCount） */
export function summarizeLatencySamples(
  samples: readonly number[],
): LatencySummary {
  if (samples.length === 0) {
    throw new Error('summarizeLatencySamples 需要至少 1 个耗时样本');
  }

  let sum = 0;
  let minVal = Number.POSITIVE_INFINITY;
  let maxVal = Number.NEGATIVE_INFINITY;

  for (let i = 0; i < samples.length; i += 1) {
    const value = samples[i];
    if (!Number.isFinite(value) || value < 0) {
      throw new Error(
        `耗时样本下标 ${i} 必须为非负有限数值，实际为 ${String(value)}`,
      );
    }
    sum += value;
    if (value < minVal) {
      minVal = value;
    }
    if (value > maxVal) {
      maxVal = value;
    }
  }

  return {
    sampleCount: samples.length,
    minMs: minVal,
    p50Ms: computePercentile(samples, 50),
    p95Ms: computePercentile(samples, 95),
    maxMs: maxVal,
    meanMs: sum / samples.length,
  };
}

function isWithinHardBudget(spec: MetricBudgetSpec, value: number): boolean {
  if (spec.higherIsBetter) {
    return spec.strictBound ? value > spec.budgetLimit : value >= spec.budgetLimit;
  }
  return spec.strictBound ? value < spec.budgetLimit : value <= spec.budgetLimit;
}

function isValidPositiveMetric(value: number | undefined): value is number {
  return typeof value === 'number' && Number.isFinite(value) && value > 0;
}

/**
 * 首次建立基线评估（`mode: 'initial_baseline'`）：
 * - 强制要求全部 `REQUIRED_P10_METRICS`（7 项必测指标）齐全且为有效正数，严禁仅传 1 个指标判通过；
 * - 强制所有指标均满足 P10 硬预算上限（不得把超预算的首测直接当作基线放行）；
 * - 通过时返回诚实状态 `INITIAL_BASELINE_ESTABLISHED`（与历史回归门禁 `PASSED_REGRESSION_GATE` 严格区分）。
 */
export function evaluateInitialBaseline(
  current: P10MetricSnapshot,
): RegressionGateReport {
  const results: RegressionMetricEvaluation[] = [];
  const failedMetrics: P10MetricName[] = [];
  const missingCurrentMetrics: P10MetricName[] = [];

  for (const metricName of REQUIRED_P10_METRICS) {
    const spec = P10_METRIC_SPECS[metricName];
    const curVal = current[metricName];

    if (!isValidPositiveMetric(curVal)) {
      missingCurrentMetrics.push(metricName);
      failedMetrics.push(metricName);
      results.push({
        metric: metricName,
        unit: spec.unit,
        higherIsBetter: spec.higherIsBetter,
        baselineValue: null,
        currentValue: null,
        budgetLimit: spec.budgetLimit,
        regressionRatio: null,
        exceededRegressionThreshold: false,
        exceededBudget: true,
        missingBaseline: true,
        missingCurrent: true,
        passed: false,
        reason: `首次建档缺少必测指标 ${metricName} 的有效正数采样值 (current=${String(curVal)})`,
      });
      continue;
    }

    const exceededBudget = !isWithinHardBudget(spec, curVal);
    const passed = !exceededBudget;
    if (!passed) {
      failedMetrics.push(metricName);
    }

    results.push({
      metric: metricName,
      unit: spec.unit,
      higherIsBetter: spec.higherIsBetter,
      baselineValue: null,
      currentValue: curVal,
      budgetLimit: spec.budgetLimit,
      regressionRatio: null,
      exceededRegressionThreshold: false,
      exceededBudget,
      missingBaseline: true,
      missingCurrent: false,
      passed,
      reason: exceededBudget
        ? `首次建档指标 ${metricName} 实测 ${curVal}${spec.unit} 超出 P10 硬预算 ${spec.budgetLimit}${spec.unit}，拒绝将劣质首测作为基线`
        : null,
    });
  }

  if (missingCurrentMetrics.length > 0) {
    return {
      mode: 'initial_baseline',
      status: 'FAILED_MISSING_REQUIRED_METRICS',
      passed: false,
      maxRegressionRatio: P10_TARGETS.maxRegressionRatio,
      requiredMetrics: REQUIRED_P10_METRICS,
      evaluatedCount: results.length,
      missingBaselineMetrics: REQUIRED_P10_METRICS,
      missingCurrentMetrics,
      results,
      failedMetrics,
      error: `首次建立 P10 基线缺少必测指标 (${missingCurrentMetrics.join(', ')})，拒绝部分指标假绿`,
    };
  }

  if (failedMetrics.length > 0) {
    return {
      mode: 'initial_baseline',
      status: 'FAILED_BUDGET_OR_REGRESSION',
      passed: false,
      maxRegressionRatio: P10_TARGETS.maxRegressionRatio,
      requiredMetrics: REQUIRED_P10_METRICS,
      evaluatedCount: results.length,
      missingBaselineMetrics: REQUIRED_P10_METRICS,
      missingCurrentMetrics: [],
      results,
      failedMetrics,
      error: `首次建立 P10 基线存在超出绝对预算的指标 (${failedMetrics.join(', ')})`,
    };
  }

  return {
    mode: 'initial_baseline',
    status: 'INITIAL_BASELINE_ESTABLISHED',
    passed: true,
    maxRegressionRatio: P10_TARGETS.maxRegressionRatio,
    requiredMetrics: REQUIRED_P10_METRICS,
    evaluatedCount: results.length,
    missingBaselineMetrics: REQUIRED_P10_METRICS,
    missingCurrentMetrics: [],
    results,
    failedMetrics: [],
    error: null,
  };
}

/**
 * 评估当前指标相对历史冻结基线的 10% 性能回归门禁（`mode: 'regression_gate'`）。
 * 规则：
 * 1. 强制校验全部 `REQUIRED_P10_METRICS`（7 项必测指标），严禁仅传 1 个合格指标就判通过；
 * 2. 若缺少历史基线（`baseline === null` 或任一必测指标缺少有效历史值），诚实返回
 *    `FAILED_MISSING_HISTORY_BASELINE`（需改走 `evaluateInitialBaseline` 首次建档，绝不造假绿）；
 * 3. 若任一必测指标退化比例严格大于 `maxRegressionRatio`（默认 0.10 = 10%）或超出 P10 硬预算，
 *    返回 `FAILED_BUDGET_OR_REGRESSION`。
 */
export function evaluateRegressionGate(
  baseline: P10MetricSnapshot | null,
  current: P10MetricSnapshot,
  maxRegressionRatio: number = P10_TARGETS.maxRegressionRatio,
): RegressionGateReport {
  if (
    !Number.isFinite(maxRegressionRatio) ||
    maxRegressionRatio < 0 ||
    maxRegressionRatio >= 1
  ) {
    return {
      mode: 'regression_gate',
      status: 'FAILED_INVALID_CONFIG',
      passed: false,
      maxRegressionRatio,
      requiredMetrics: REQUIRED_P10_METRICS,
      evaluatedCount: 0,
      missingBaselineMetrics: [],
      missingCurrentMetrics: [],
      results: [],
      failedMetrics: [],
      error: `非法退化比例阈值 maxRegressionRatio=${String(maxRegressionRatio)}`,
    };
  }

  const results: RegressionMetricEvaluation[] = [];
  const failedMetrics: P10MetricName[] = [];
  const missingBaselineMetrics: P10MetricName[] = [];
  const missingCurrentMetrics: P10MetricName[] = [];

  for (const metricName of REQUIRED_P10_METRICS) {
    const spec = P10_METRIC_SPECS[metricName];
    const baseVal = baseline?.[metricName];
    const curVal = current[metricName];
    const validBase = isValidPositiveMetric(baseVal) ? baseVal : null;
    const validCur = isValidPositiveMetric(curVal) ? curVal : null;

    if (validBase === null) {
      missingBaselineMetrics.push(metricName);
    }
    if (validCur === null) {
      missingCurrentMetrics.push(metricName);
    }

    if (validBase === null || validCur === null) {
      failedMetrics.push(metricName);
      const exceededBudget = validCur !== null ? !isWithinHardBudget(spec, validCur) : true;
      const reason =
        validCur === null
          ? `必测指标 ${metricName} 缺少有效正数当前采样值 (current=${String(curVal)})`
          : `必测指标 ${metricName} 缺少有效历史冻结基线值 (baseline=${String(baseVal)})，无法执行 10% 历史回归比对`;
      results.push({
        metric: metricName,
        unit: spec.unit,
        higherIsBetter: spec.higherIsBetter,
        baselineValue: validBase,
        currentValue: validCur,
        budgetLimit: spec.budgetLimit,
        regressionRatio: null,
        exceededRegressionThreshold: false,
        exceededBudget,
        missingBaseline: validBase === null,
        missingCurrent: validCur === null,
        passed: false,
        reason,
      });
      continue;
    }

    const regressionRatio = spec.higherIsBetter
      ? (validBase - validCur) / validBase
      : (validCur - validBase) / validBase;
    const exceededRegressionThreshold = regressionRatio > maxRegressionRatio;
    const exceededBudget = !isWithinHardBudget(spec, validCur);
    const passed = !exceededRegressionThreshold && !exceededBudget;

    let reason: string | null = null;
    if (exceededRegressionThreshold && exceededBudget) {
      reason = `指标 ${metricName} 退化 ${(regressionRatio * 100).toFixed(2)}% 超过 ${(maxRegressionRatio * 100).toFixed(0)}% 阈值，且超出 P10 绝对预算 ${spec.budgetLimit}${spec.unit}`;
    } else if (exceededRegressionThreshold) {
      reason = `指标 ${metricName} 退化 ${(regressionRatio * 100).toFixed(2)}% 超过 ${(maxRegressionRatio * 100).toFixed(0)}% 阈值`;
    } else if (exceededBudget) {
      reason = `指标 ${metricName} 当前值 ${validCur}${spec.unit} 超出 P10 绝对预算 ${spec.budgetLimit}${spec.unit}`;
    }

    if (!passed) {
      failedMetrics.push(metricName);
    }

    results.push({
      metric: metricName,
      unit: spec.unit,
      higherIsBetter: spec.higherIsBetter,
      baselineValue: validBase,
      currentValue: validCur,
      budgetLimit: spec.budgetLimit,
      regressionRatio,
      exceededRegressionThreshold,
      exceededBudget,
      missingBaseline: false,
      missingCurrent: false,
      passed,
      reason,
    });
  }

  if (missingCurrentMetrics.length > 0) {
    return {
      mode: 'regression_gate',
      status: 'FAILED_MISSING_REQUIRED_METRICS',
      passed: false,
      maxRegressionRatio,
      requiredMetrics: REQUIRED_P10_METRICS,
      evaluatedCount: results.length,
      missingBaselineMetrics,
      missingCurrentMetrics,
      results,
      failedMetrics,
      error: `当前采样缺少 P10 必测指标 (${missingCurrentMetrics.join(', ')})，拒绝部分指标假绿`,
    };
  }

  if (missingBaselineMetrics.length > 0) {
    return {
      mode: 'regression_gate',
      status: 'FAILED_MISSING_HISTORY_BASELINE',
      passed: false,
      maxRegressionRatio,
      requiredMetrics: REQUIRED_P10_METRICS,
      evaluatedCount: results.length,
      missingBaselineMetrics,
      missingCurrentMetrics: [],
      results,
      failedMetrics,
      error: `缺少历史冻结基线指标 (${missingBaselineMetrics.join(', ')})；首次建档请显式调用 evaluateInitialBaseline`,
    };
  }

  if (failedMetrics.length > 0) {
    return {
      mode: 'regression_gate',
      status: 'FAILED_BUDGET_OR_REGRESSION',
      passed: false,
      maxRegressionRatio,
      requiredMetrics: REQUIRED_P10_METRICS,
      evaluatedCount: results.length,
      missingBaselineMetrics: [],
      missingCurrentMetrics: [],
      results,
      failedMetrics,
      error: `P10 回归或硬预算门禁未通过 (${failedMetrics.join(', ')})`,
    };
  }

  return {
    mode: 'regression_gate',
    status: 'PASSED_REGRESSION_GATE',
    passed: true,
    maxRegressionRatio,
    requiredMetrics: REQUIRED_P10_METRICS,
    evaluatedCount: results.length,
    missingBaselineMetrics: [],
    missingCurrentMetrics: [],
    results,
    failedMetrics: [],
    error: null,
  };
}

/**
 * 故障注入自检：同时验证健康全量对照、>10% 退化拦截、硬预算越界拦截、
 * 「仅传 1 个合格指标假绿」拦截、以及「缺失历史基线诚实拒绝 vs 首次建档显式通过」。
 */
export function verifyRegressionGateCatchesDegradation(): RegressionGateFaultInjectionResult {
  const baseline: Record<P10MetricName, number> = {
    coldStartP95Ms: 320,
    externalRefreshP95Ms: 110,
    aiLocalPreprocessP95Ms: 18,
    aiFirstVisibleTextFrameMs: 12.5,
    idleMemoryP95Mb: 96,
    frameBudget60HzP95Ms: 14.2,
    frameMinFps60Hz: 59.5,
  };

  // 1. 健康全量对照（7 项必测齐全、波动在 5% 以内且满足全部绝对预算）
  const healthyCurrent: Record<P10MetricName, number> = {
    coldStartP95Ms: 332,
    externalRefreshP95Ms: 114,
    aiLocalPreprocessP95Ms: 18.8,
    aiFirstVisibleTextFrameMs: 13.0,
    idleMemoryP95Mb: 99,
    frameBudget60HzP95Ms: 14.8,
    frameMinFps60Hz: 59.0,
  };
  const healthyReport = evaluateRegressionGate(
    baseline,
    healthyCurrent,
    P10_TARGETS.maxRegressionRatio,
  );

  // 2. 故障注入：五项指标退化 >10%（含首帧文本与越高越好的 FPS 反向退化）
  const degradedCurrent: Record<P10MetricName, number> = {
    coldStartP95Ms: 375, // +17.19%
    externalRefreshP95Ms: 126, // +14.55%
    aiLocalPreprocessP95Ms: 22, // +22.22%
    aiFirstVisibleTextFrameMs: 15.2, // +21.60%
    idleMemoryP95Mb: 98, // 正常
    frameBudget60HzP95Ms: 14.5, // 正常
    frameMinFps60Hz: 52.0, // -12.61% 且低于 57fps
  };
  const degradedReport = evaluateRegressionGate(
    baseline,
    degradedCurrent,
    P10_TARGETS.maxRegressionRatio,
  );

  // 3. 绝对预算越界故障注入（全量 7 项齐全，coldStart 相对基线仅 +3.06%，但超过 < 500ms 硬预算）
  const highBaseline: Record<P10MetricName, number> = {
    ...baseline,
    coldStartP95Ms: 490,
  };
  const overBudgetCurrent: Record<P10MetricName, number> = {
    ...healthyCurrent,
    coldStartP95Ms: 505,
  };
  const budgetReport = evaluateRegressionGate(
    highBaseline,
    overBudgetCurrent,
    P10_TARGETS.maxRegressionRatio,
  );

  // 4. 仅传 1 个合格指标假绿故障注入：必须拒绝并诚实报告缺失必测指标
  const partialMetricReport = evaluateRegressionGate(
    { coldStartP95Ms: 320 },
    { coldStartP95Ms: 300 },
    P10_TARGETS.maxRegressionRatio,
  );
  const partialInitialReport = evaluateInitialBaseline({ coldStartP95Ms: 300 });

  // 5. 缺失历史基线 vs 首次建立基线显式区分
  const missingBaselineReport = evaluateRegressionGate(
    null,
    healthyCurrent,
    P10_TARGETS.maxRegressionRatio,
  );
  const initialBaselineReport = evaluateInitialBaseline(healthyCurrent);
  const badInitialBaselineReport = evaluateInitialBaseline({
    ...healthyCurrent,
    idleMemoryP95Mb: 210,
  });

  const expectedDegraded: readonly P10MetricName[] = [
    'coldStartP95Ms',
    'externalRefreshP95Ms',
    'aiLocalPreprocessP95Ms',
    'aiFirstVisibleTextFrameMs',
    'frameMinFps60Hz',
  ];
  const allExpectedDetected = expectedDegraded.every((name) =>
    degradedReport.failedMetrics.includes(name),
  );
  const healthyControlPassed =
    healthyReport.passed && healthyReport.status === 'PASSED_REGRESSION_GATE';
  const degradedRejected =
    !degradedReport.passed &&
    degradedReport.status === 'FAILED_BUDGET_OR_REGRESSION' &&
    allExpectedDetected;
  const budgetViolationRejected =
    !budgetReport.passed &&
    budgetReport.status === 'FAILED_BUDGET_OR_REGRESSION' &&
    budgetReport.failedMetrics.includes('coldStartP95Ms');
  const partialMetricFakeGreenRejected =
    !partialMetricReport.passed &&
    partialMetricReport.status === 'FAILED_MISSING_REQUIRED_METRICS' &&
    partialMetricReport.missingCurrentMetrics.length === REQUIRED_P10_METRICS.length - 1 &&
    !partialInitialReport.passed &&
    partialInitialReport.status === 'FAILED_MISSING_REQUIRED_METRICS';
  const missingBaselineHonestlyFlagged =
    !missingBaselineReport.passed &&
    missingBaselineReport.status === 'FAILED_MISSING_HISTORY_BASELINE' &&
    missingBaselineReport.missingBaselineMetrics.length === REQUIRED_P10_METRICS.length;
  const initialBaselineModeVerified =
    initialBaselineReport.passed &&
    initialBaselineReport.status === 'INITIAL_BASELINE_ESTABLISHED' &&
    !badInitialBaselineReport.passed &&
    badInitialBaselineReport.status === 'FAILED_BUDGET_OR_REGRESSION';

  return {
    passed:
      healthyControlPassed &&
      degradedRejected &&
      budgetViolationRejected &&
      partialMetricFakeGreenRejected &&
      missingBaselineHonestlyFlagged &&
      initialBaselineModeVerified,
    healthyControlPassed,
    degradedRejected,
    budgetViolationRejected,
    partialMetricFakeGreenRejected,
    missingBaselineHonestlyFlagged,
    initialBaselineModeVerified,
    detectedDegradedMetrics: degradedReport.failedMetrics,
    degradedReport,
    healthyReport,
    partialMetricReport,
    missingBaselineReport,
    initialBaselineReport,
  };
}

/** 按 Unicode 标量值对多段文本执行确定性预算截断，模拟 AI Commit 本地上下文预处理管线 */
export function runDeterministicAiTextBudgetPreprocess(
  segments: readonly string[],
  charBudget: number = DEFAULT_LOCAL_AI_PREPROCESS_CHAR_BUDGET,
): { promptText: string; scalarCount: number; truncated: boolean } {
  const safeBudget = Math.max(1, Math.floor(charBudget));
  const outputParts: string[] = [];
  let usedScalars = 0;
  let truncated = false;

  for (const segment of segments) {
    if (usedScalars >= safeBudget) {
      truncated = true;
      break;
    }
    const scalars = Array.from(segment);
    const remaining = safeBudget - usedScalars;
    if (scalars.length <= remaining) {
      outputParts.push(segment);
      usedScalars += scalars.length;
    } else {
      outputParts.push(scalars.slice(0, remaining).join(''));
      usedScalars = safeBudget;
      truncated = true;
      break;
    }
  }

  return {
    promptText: outputParts.join(''),
    scalarCount: usedScalars,
    truncated,
  };
}

/** 按冻结分片预算将 Diff 文本切分为有界分块，用于校验 500 行 / 128 KiB 分块不变量 */
function sliceDiffLinesByChunkBudget(
  diffText: string,
  thresholds: DiffThresholds,
): { chunkCount: number; maxChunkLines: number; maxChunkBytes: number } {
  const lines = diffText.split('\n');
  let chunkCount = 0;
  let maxChunkLines = 0;
  let maxChunkBytes = 0;
  let currentLines = 0;
  let currentBytes = 0;

  for (const line of lines) {
    const lineBytes = Buffer.byteLength(line, 'utf8') + 1;
    const wouldExceedLines = currentLines + 1 > thresholds.diffChunkMaxLines;
    const wouldExceedBytes =
      currentLines > 0 && currentBytes + lineBytes > thresholds.diffChunkMaxBytes;

    if (wouldExceedLines || wouldExceedBytes) {
      chunkCount += 1;
      if (currentLines > maxChunkLines) {
        maxChunkLines = currentLines;
      }
      if (currentBytes > maxChunkBytes) {
        maxChunkBytes = currentBytes;
      }
      currentLines = 0;
      currentBytes = 0;
    }

    currentLines += 1;
    currentBytes += lineBytes;
  }

  if (currentLines > 0) {
    chunkCount += 1;
    if (currentLines > maxChunkLines) {
      maxChunkLines = currentLines;
    }
    if (currentBytes > maxChunkBytes) {
      maxChunkBytes = currentBytes;
    }
  }

  return { chunkCount, maxChunkLines, maxChunkBytes };
}

function readThresholdsContractFixture(): DiffThresholds {
  const rawText = fs.readFileSync(THRESHOLDS_FIXTURE_PATH, 'utf8');
  const parsed: unknown = JSON.parse(rawText);
  if (parsed === null || typeof parsed !== 'object') {
    throw new Error('thresholds.json 根节点必须为对象');
  }
  const diffThresholdsRaw: unknown = Reflect.get(parsed, 'diffThresholds');
  if (diffThresholdsRaw === null || typeof diffThresholdsRaw !== 'object') {
    throw new Error('thresholds.json 缺少 diffThresholds 对象');
  }

  const readNumber = (key: keyof DiffThresholds): number => {
    const val: unknown = Reflect.get(diffThresholdsRaw, key);
    if (typeof val !== 'number' || !Number.isFinite(val)) {
      throw new Error(`thresholds.json diffThresholds.${key} 不是有效数字`);
    }
    return val;
  };

  return {
    maxDiffLines: readNumber('maxDiffLines'),
    maxDiffBytes: readNumber('maxDiffBytes'),
    maxDiffLineChars: readNumber('maxDiffLineChars'),
    diffChunkMaxLines: readNumber('diffChunkMaxLines'),
    diffChunkMaxBytes: readNumber('diffChunkMaxBytes'),
  };
}

function buildReleaseHostRequiredMetrics(): readonly ReleaseHostRequiredMetric[] {
  return [
    {
      metric: 'coldStartP95Ms',
      status: 'REQUIRES_RELEASE_HOST',
      targetDescription: `p95 < ${P10_TARGETS.coldStartP95Ms}ms`,
      requiredConditions: {
        buildProfile: P10_RELEASE_HOST_CONDITIONS.buildProfile,
        repoScale: P10_RELEASE_HOST_CONDITIONS.repoScale,
        samplePlan: `${P10_RELEASE_HOST_CONDITIONS.coldStartSamples} 次冷启动采样`,
      },
      reason: '需要独立 release 桌面包冷启动并由真实 Tauri/WebView 首帧就绪事件打点，不能在单测环境中伪造。',
    },
    {
      metric: 'externalRefreshP95Ms',
      status: 'REQUIRES_RELEASE_HOST',
      targetDescription: `p95 < ${P10_TARGETS.externalRefreshP95Ms}ms`,
      requiredConditions: {
        buildProfile: P10_RELEASE_HOST_CONDITIONS.buildProfile,
        repoScale: P10_RELEASE_HOST_CONDITIONS.repoScale,
        samplePlan: `预热 ${P10_RELEASE_HOST_CONDITIONS.warmOperationWarmup} 次后采集 ${P10_RELEASE_HOST_CONDITIONS.warmOperationSamples} 次外部变更到渲染刷新端到端耗时`,
      },
      reason: '需要大仓（10,000+ 提交、500+ 变更）在 release 桌面宿主下触发真实外部 Git 操作并采集端到端渲染完成耗时。',
    },
    {
      metric: 'aiFirstVisibleTextFrameMs',
      status: 'REQUIRES_RELEASE_HOST',
      targetDescription: `<= ${P10_TARGETS.aiFirstVisibleTextFrameMaxMs}ms（首个可显示文本下一绘制帧呈现）`,
      requiredConditions: {
        buildProfile: P10_RELEASE_HOST_CONDITIONS.buildProfile,
        repoScale: P10_RELEASE_HOST_CONDITIONS.repoScale,
        samplePlan: `预热 ${P10_RELEASE_HOST_CONDITIONS.warmOperationWarmup} 次后采样 ${P10_RELEASE_HOST_CONDITIONS.warmOperationSamples} 次模拟 SSE 首条可显示文本到 WebView 下一绘制帧渲染完成耗时`,
      },
      reason: '需要真实桌面 WebView 合成管线与 requestAnimationFrame 绘制帧打点，无头单测不可伪造首帧渲染结果。',
    },
    {
      metric: 'idleMemoryP95Mb',
      status: 'REQUIRES_RELEASE_HOST',
      targetDescription: `p95 <= ${P10_TARGETS.idleMemoryMaxMb}MB`,
      requiredConditions: {
        buildProfile: P10_RELEASE_HOST_CONDITIONS.buildProfile,
        repoScale: P10_RELEASE_HOST_CONDITIONS.repoScale,
        samplePlan: '应用打开大仓静置 60 秒后采 30 次进程组合计 RSS 样本',
      },
      reason: '需要统计真实 release Tauri 主进程 + WebView 进程树闲置 RSS，Node 测试进程内存不可替代。',
    },
    {
      metric: 'frameBudget60HzP95Ms',
      status: 'REQUIRES_RELEASE_HOST',
      targetDescription: `p95 <= ${P10_TARGETS.frameBudget60HzMaxMs}ms (60Hz)`,
      requiredConditions: {
        buildProfile: P10_RELEASE_HOST_CONDITIONS.buildProfile,
        repoScale: P10_RELEASE_HOST_CONDITIONS.repoScale,
        samplePlan: `60Hz 显示器持续滚动 ${P10_RELEASE_HOST_CONDITIONS.scrollDurationSeconds} 秒 × ${P10_RELEASE_HOST_CONDITIONS.scrollRepeats} 轮`,
      },
      reason: '需要真实桌面 WebView 合成器渲染帧时间戳，无头环境无法采集真实帧预算。',
    },
    {
      metric: 'frameMinFps60Hz',
      status: 'REQUIRES_RELEASE_HOST',
      targetDescription: `>= ${P10_TARGETS.frameMinFps60Hz}fps (60Hz)`,
      requiredConditions: {
        buildProfile: P10_RELEASE_HOST_CONDITIONS.buildProfile,
        repoScale: P10_RELEASE_HOST_CONDITIONS.repoScale,
        samplePlan: `60Hz 显示器持续滚动 ${P10_RELEASE_HOST_CONDITIONS.scrollDurationSeconds} 秒 × ${P10_RELEASE_HOST_CONDITIONS.scrollRepeats} 轮`,
      },
      reason: '需要真实桌面 WebView 合成器帧率统计，严禁在无头单测中造假绿。',
    },
  ];
}

/**
 * 执行本地可测的 P10 预检子项（确定性种子生成、Diff 三阈值与分块预算校验、AI 本地文本截断预处理耗时采样、
 * 退化门禁故障注入自检），并对需要独立 release 桌面宿主测量的指标诚实标记为 `REQUIRES_RELEASE_HOST`。
 */
export function runLocalP10PreflightChecks(
  options: LocalP10PreflightOptions = {},
): LocalP10PreflightReport {
  const seed = options.seed ?? 20261010;
  const repoFileCount = Math.max(8, Math.floor(options.repoFileCount ?? 64));
  const aiPreprocessWarmup = Math.max(
    1,
    Math.floor(options.aiPreprocessWarmup ?? P10_RELEASE_HOST_CONDITIONS.warmOperationWarmup),
  );
  const aiPreprocessSamples = Math.max(
    5,
    Math.floor(options.aiPreprocessSamples ?? P10_RELEASE_HOST_CONDITIONS.warmOperationSamples),
  );
  const aiCharBudget = Math.max(
    256,
    Math.floor(options.aiCharBudget ?? DEFAULT_LOCAL_AI_PREPROCESS_CHAR_BUDGET),
  );

  // 1. 确定性仓库文件种子摘要
  const seededFiles = generateRepoFiles(seed, {
    fileCount: repoFileCount,
    dirDepth: 4,
    linesPerFile: 16,
  });
  let totalSeededBytes = 0;
  for (const file of seededFiles) {
    totalSeededBytes += Buffer.byteLength(file.content, 'utf8');
  }

  // 2. Diff 三阈值与分片预算校验
  const fixtureThresholds = readThresholdsContractFixture();
  const fixtureMatchesRuntimeThresholds =
    fixtureThresholds.maxDiffLines === DEFAULT_DIFF_THRESHOLDS.maxDiffLines &&
    fixtureThresholds.maxDiffBytes === DEFAULT_DIFF_THRESHOLDS.maxDiffBytes &&
    fixtureThresholds.maxDiffLineChars === DEFAULT_DIFF_THRESHOLDS.maxDiffLineChars &&
    fixtureThresholds.diffChunkMaxLines === DEFAULT_DIFF_THRESHOLDS.diffChunkMaxLines &&
    fixtureThresholds.diffChunkMaxBytes === DEFAULT_DIFF_THRESHOLDS.diffChunkMaxBytes;

  const thresholdSamples = generateThresholdDiffSamples(seed);
  const violations: string[] = [];
  if (!fixtureMatchesRuntimeThresholds) {
    violations.push('thresholds.json 与 src/lib/ipc.ts 的 DEFAULT_DIFF_THRESHOLDS 不一致');
  }
  if (thresholdSamples.overMaxLines.lineCount <= fixtureThresholds.maxDiffLines) {
    violations.push('overMaxLines 样本未能严格超过 maxDiffLines 阈值');
  }
  if (thresholdSamples.overMaxBytes.byteLength <= fixtureThresholds.maxDiffBytes) {
    violations.push('overMaxBytes 样本未能严格超过 maxDiffBytes 阈值');
  }
  if (thresholdSamples.overMaxLineChars.maxLineChars <= fixtureThresholds.maxDiffLineChars) {
    violations.push('overMaxLineChars 样本未能严格超过 maxDiffLineChars 阈值');
  }
  if (countUnicodeScalars('a🚀b') !== 3) {
    violations.push('Unicode 标量字符计数语义不符合契约');
  }

  const chunkedLines = sliceDiffLinesByChunkBudget(
    thresholdSamples.overMaxLines.diffText,
    fixtureThresholds,
  );
  const chunkedBytes = sliceDiffLinesByChunkBudget(
    thresholdSamples.overMaxBytes.diffText,
    fixtureThresholds,
  );
  const maxChunkLinesObserved = Math.max(
    chunkedLines.maxChunkLines,
    chunkedBytes.maxChunkLines,
  );
  const maxChunkBytesObserved = Math.max(
    chunkedLines.maxChunkBytes,
    chunkedBytes.maxChunkBytes,
  );

  if (maxChunkLinesObserved > fixtureThresholds.diffChunkMaxLines) {
    violations.push(
      `分片最大行数 ${maxChunkLinesObserved} 超出预算 ${fixtureThresholds.diffChunkMaxLines}`,
    );
  }
  if (maxChunkBytesObserved > fixtureThresholds.diffChunkMaxBytes) {
    violations.push(
      `分片最大字节数 ${maxChunkBytesObserved} 超出预算 ${fixtureThresholds.diffChunkMaxBytes}`,
    );
  }

  const diffBudgetCheck: LocalDiffBudgetCheckSummary = {
    status: violations.length === 0 ? 'PASSED' : 'FAILED',
    fixtureMatchesRuntimeThresholds,
    thresholds: fixtureThresholds,
    overMaxLinesCount: thresholdSamples.overMaxLines.lineCount,
    overMaxBytesSize: thresholdSamples.overMaxBytes.byteLength,
    overMaxLineCharsCount: thresholdSamples.overMaxLineChars.maxLineChars,
    chunkCountForOverLines: chunkedLines.chunkCount,
    maxChunkLinesObserved,
    maxChunkBytesObserved,
    violations,
  };

  // 3. AI 本地文本截断/预算预处理微基准（含预热与正式采样）
  const preprocessSegments: string[] = [
    ...seededFiles.map((file) => `diff --git a/${file.relativePath} b/${file.relativePath}\n${file.content}`),
    thresholdSamples.overMaxLineChars.diffText,
  ];

  for (let i = 0; i < aiPreprocessWarmup; i += 1) {
    runDeterministicAiTextBudgetPreprocess(preprocessSegments, aiCharBudget);
  }

  const latencySamplesMs: number[] = [];
  let lastPreprocessResult = runDeterministicAiTextBudgetPreprocess(
    preprocessSegments,
    aiCharBudget,
  );
  for (let i = 0; i < aiPreprocessSamples; i += 1) {
    const t0 = performance.now();
    lastPreprocessResult = runDeterministicAiTextBudgetPreprocess(
      preprocessSegments,
      aiCharBudget,
    );
    const elapsedMs = Math.max(0, performance.now() - t0);
    latencySamplesMs.push(elapsedMs);
  }

  const latencySummary = summarizeLatencySamples(latencySamplesMs);
  const withinBudget =
    latencySummary.p95Ms < P10_TARGETS.aiLocalPreprocessP95Ms &&
    lastPreprocessResult.scalarCount <= aiCharBudget &&
    lastPreprocessResult.truncated;

  const aiPreprocessCheck: LocalAiPreprocessCheckSummary = {
    status: withinBudget ? 'PASSED' : 'FAILED',
    charBudget: aiCharBudget,
    warmupCount: aiPreprocessWarmup,
    sampleCount: aiPreprocessSamples,
    truncatedObserved: lastPreprocessResult.truncated,
    outputScalarCount: lastPreprocessResult.scalarCount,
    latency: latencySummary,
    budgetP95LimitMs: P10_TARGETS.aiLocalPreprocessP95Ms,
    withinBudget,
  };

  // 4. 退化门禁故障注入自检
  const regressionGateSelfCheck = verifyRegressionGateCatchesDegradation();

  // 5. 诚实标记需要独立 release 桌面宿主的指标
  const releaseHostRequiredMetrics = buildReleaseHostRequiredMetrics();

  const localChecksPassed =
    diffBudgetCheck.status === 'PASSED' &&
    aiPreprocessCheck.status === 'PASSED' &&
    regressionGateSelfCheck.passed;

  return {
    stage: 'P10',
    seed,
    overallStatus: localChecksPassed
      ? 'LOCAL_PREFLIGHT_PASSED_HOST_PENDING'
      : 'LOCAL_PREFLIGHT_FAILED',
    localChecksPassed,
    releaseHostMetricsPending: releaseHostRequiredMetrics.length > 0,
    seededSummary: {
      fileCount: seededFiles.length,
      totalBytes: totalSeededBytes,
      firstRelativePath: seededFiles[0]?.relativePath ?? null,
      lastRelativePath:
        seededFiles.length > 0
          ? seededFiles[seededFiles.length - 1].relativePath
          : null,
    },
    diffBudgetCheck,
    aiPreprocessCheck,
    regressionGateSelfCheck,
    releaseHostRequiredMetrics,
  };
}
