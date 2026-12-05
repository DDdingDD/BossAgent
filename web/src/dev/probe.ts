// 只读页面探针（M4 开发期，ARCH §9.7）的纯函数：表单值 → 请求体、步骤 → 一行摘要。无 React 依赖，便于 Vitest。

import type { PageProbeBody } from '../api';
import type { PageProbeReport, PageProbeStep, ProbeFlow } from '../types';

export const PROBE_FLOWS: ProbeFlow[] = ['greet', 'message', 'exchange'];

/** 正整数表单值 → 数字；空 / 非整数 / 非正数 → null。 */
function positiveInt(text: string): number | null {
  if (text.trim() === '') return null;
  const value = Number(text);
  return Number.isInteger(value) && value > 0 ? value : null;
}

/**
 * 表单值 → `POST /api/dev/page-probe` 请求体。岗位 id 不是正整数 → null（不发请求）；
 * `city_code` 留空 / 非法 → 不传（服务端按岗位城市 → 全国）；`open_detail` 只对 greet 流程有意义，其余流程固定 false。
 */
export function probeBody(jobId: string, flow: ProbeFlow, openDetail: boolean, cityCode: string): PageProbeBody | null {
  const job_id = positiveInt(jobId);
  if (job_id === null) return null;
  const body: PageProbeBody = { job_id, flow, open_detail: flow === 'greet' ? openDetail : false };
  const city_code = positiveInt(cityCode);
  if (city_code !== null) body.city_code = city_code;
  return body;
}

/** 主动跳过的原因（`data.skipped === true`），否则 null。 */
export function skippedReason(step: PageProbeStep): string | null {
  const data = step.data;
  if (!data || data.skipped !== true) return null;
  return typeof data.reason === 'string' ? data.reason : 'skipped';
}

/** 步骤状态：`✓ 123 ms` · `– disabled`（主动跳过及原因）· `✗ PLATFORM_UNAVAILABLE：…`。 */
export function probeStepStatus(step: PageProbeStep): string {
  const skipped = skippedReason(step);
  if (!step.ok) return `✗ ${step.error ?? ''}`.trim();
  return skipped ? `– ${skipped}` : `✓ ${step.ms} ms`;
}

/** 一行摘要：`wait_for_card ✓ 123 ms`。 */
export function probeStepLine(step: PageProbeStep): string {
  return `${step.step} ${probeStepStatus(step)}`;
}

/** 失败步骤数（跳过不算失败）。 */
export function failedStepCount(report: PageProbeReport): number {
  return report.steps.filter((step) => !step.ok).length;
}

/** 一份报告的纯文本摘要：头部 + 每步一行，便于连同 JSON 一起回传。 */
export function probeSummary(report: PageProbeReport): string {
  const head = `${report.flow} #${report.job_id} ${report.company} · ${report.job_title} · ${report.city} · ${report.ok ? 'ok' : 'failed'} · clicks=${report.clicks} · open_detail=${report.open_detail}`;
  return [head, ...report.steps.map(probeStepLine)].join('\n');
}
