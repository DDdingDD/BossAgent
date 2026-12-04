// 岗位卡片 / 详情抽屉的展示映射：粗评分徽标、在招状态、位置与公司文案。

import type { BrandInfo, JobCard } from '../types';

export function formatScore(score: number | null): string {
  return score === null ? '' : score.toFixed(1);
}

/** 评分徽标配色，按服务端 `fit_level`（scoring/coarse.rs FIT_* 阈值）分档；无评分按低相关显示。 */
const SCORE_TONE: Record<string, string> = {
  优先查看: 'bg-ok-soft text-ok',
  可以看看: 'bg-accent-soft text-accent',
  低相关: 'bg-canvas text-ink-3 border border-border',
  存在明显门槛: 'bg-warn-soft text-warn',
};

export function scoreTone(fitLevel: string | null): string {
  return (fitLevel && SCORE_TONE[fitLevel]) || SCORE_TONE.低相关;
}

/** 在招状态徽标：招聘中绿，其余弱化。 */
export function liveTone(liveStatus: string): string {
  return liveStatus === 'open' ? 'bg-ok-soft text-ok' : 'bg-canvas text-ink-3 border border-border';
}

/** 城市 · 区域 */
export function locationText(job: Pick<JobCard, 'city' | 'district'>): string {
  return [job.city, job.district].filter(Boolean).join(' · ');
}

/** 行业 · 规模 · 融资阶段 */
export function brandText(brand: BrandInfo | null): string {
  if (!brand) return '';
  return [brand.industry, brand.scale, brand.stage].filter(Boolean).join(' · ');
}

/** 门槛（薪资 / 经验 / 学历）取值 → i18n 键后缀。 */
export function gateKey(value: string | null | undefined): 'matched' | 'near' | 'risk' | 'unknown' {
  return value === 'matched' || value === 'near' || value === 'risk' ? value : 'unknown';
}

/** 覆盖率 0–1 → 百分比；null 显示「—」。 */
export function formatCoverage(coverage: number | null | undefined): string {
  return typeof coverage === 'number' ? `${Math.round(coverage * 100)}%` : '—';
}
