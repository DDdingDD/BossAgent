// 面试报告与问答记录的纯函数（M5，PRD §3.8 / AC-08-3 … AC-08-5）：问答按题号分组、方案权重 × 报告评分合并成维度表、
// 雷达图顶点。渲染见 InterviewReport.tsx / RadarChart.tsx；这里不碰 React，Vitest 在 node 环境直接测试。
// `outline`（逐题主题）只回给 Agent，详情里没有它，这里自然也不会渲染。

import type { InterviewMessage, InterviewPlanView, InterviewReport } from '../types';

/** 一题的问答记录；题号 0 = 首题提出之前的开场与面试官总评。 */
export interface QuestionGroup {
  question_no: number;
  messages: InterviewMessage[];
}

/** 按题号升序分组，组内保持记录顺序（服务端已按 id 升序返回）。 */
export function groupMessages(messages: InterviewMessage[]): QuestionGroup[] {
  const groups = new Map<number, InterviewMessage[]>();
  for (const message of messages) {
    const list = groups.get(message.question_no);
    if (list) list.push(message);
    else groups.set(message.question_no, [message]);
  }
  return [...groups.entries()]
    .sort((a, b) => a[0] - b[0])
    .map(([question_no, list]) => ({ question_no, messages: list }));
}

export function findGroup(groups: QuestionGroup[], questionNo: number): QuestionGroup | undefined {
  return groups.find((group) => group.question_no === questionNo);
}

/** 题干：该题的题目与追问文本（按记录顺序）。 */
export function questionTexts(group: QuestionGroup | undefined): string[] {
  return group === undefined ? [] : group.messages.filter((m) => m.kind === 'question' || m.kind === 'followup').map((m) => m.content);
}

export function hasAnswer(group: QuestionGroup | undefined): boolean {
  return group !== undefined && group.messages.some((m) => m.kind === 'answer');
}

export function isSkipped(group: QuestionGroup | undefined): boolean {
  return group !== undefined && group.messages.some((m) => m.kind === 'skip');
}

export interface DimensionRow {
  key: string;
  name: string;
  weight: number;
  /** 1–5；报告缺该维度（服务端已校验 key 集合相同，不应发生）时为 0。 */
  score: number;
  comment: string;
}

/** 方案维度 × 报告评分，按方案权重顺序。 */
export function dimensionRows(plan: InterviewPlanView, report: InterviewReport): DimensionRow[] {
  return plan.dimensions.map((dimension) => {
    const scored = report.dimensions.find((item) => item.key === dimension.key);
    return { key: dimension.key, name: dimension.name, weight: dimension.weight, score: scored?.score ?? 0, comment: scored?.comment ?? '' };
  });
}

/** 维度评分满分（`plan.rs` / `report.rs` 的 1–5）。 */
export const RADAR_MAX_SCORE = 5;
/** 网格环数（每环 = 满分的 1/5）。 */
export const RADAR_RINGS = 5;
/** 雷达图至少三个轴才成图（方案要求 5–12 个维度）。 */
export const RADAR_MIN_AXES = 3;

export interface RadarPoint {
  x: number;
  y: number;
}

export interface RadarGeometry {
  center: RadarPoint;
  /** 最外环半径（已留出标签空间）。 */
  radius: number;
  /** 各轴的单位方向：第 0 个在正上方，顺时针。 */
  axes: RadarPoint[];
  /** 由内向外的网格多边形顶点。 */
  rings: RadarPoint[][];
  /** 评分多边形顶点；评分越低越靠中心。 */
  polygon: RadarPoint[];
  /** 标签位置（顶点外侧一点）。 */
  labels: { point: RadarPoint; anchor: 'start' | 'middle' | 'end' }[];
}

/**
 * 雷达图几何：正 n 边形，轴从正上方起顺时针均分；画布 `size` × `size`。
 * 轴数不足 [`RADAR_MIN_AXES`] 时各数组为空（调用方不画图）。
 */
export function radarGeometry(scores: number[], size: number, maxScore = RADAR_MAX_SCORE): RadarGeometry {
  const center = { x: size / 2, y: size / 2 };
  const radius = Math.max(0, size / 2 - 48);
  const n = scores.length;
  if (n < RADAR_MIN_AXES) return { center, radius, axes: [], rings: [], polygon: [], labels: [] };
  const point = (dir: RadarPoint, r: number): RadarPoint => ({ x: center.x + dir.x * r, y: center.y + dir.y * r });
  const axes = scores.map((_, index) => {
    const angle = -Math.PI / 2 + (2 * Math.PI * index) / n;
    return { x: Math.cos(angle), y: Math.sin(angle) };
  });
  const rings = Array.from({ length: RADAR_RINGS }, (_, ring) => axes.map((dir) => point(dir, (radius * (ring + 1)) / RADAR_RINGS)));
  const clamp = (score: number) => Math.min(Math.max(Number.isFinite(score) ? score : 0, 0), maxScore);
  const polygon = scores.map((score, index) => point(axes[index], (radius * clamp(score)) / maxScore));
  const labels = axes.map((dir) => ({
    point: point(dir, radius + 12),
    anchor: (Math.abs(dir.x) < 0.01 ? 'middle' : dir.x > 0 ? 'start' : 'end') as 'start' | 'middle' | 'end',
  }));
  return { center, radius, axes, rings, polygon, labels };
}

/** SVG `points` 属性（多边形 / 折线）。 */
export function svgPoints(points: RadarPoint[]): string {
  return points.map((p) => `${p.x.toFixed(1)},${p.y.toFixed(1)}`).join(' ');
}

/** 轴标签：维度名 + 评分；名字过长时截断（完整名称在表格与提示里）。 */
export function radarLabel(name: string, score: number, max = 10): string {
  const chars = [...name.trim()];
  return `${chars.length > max ? `${chars.slice(0, max).join('')}…` : chars.join('')} ${score}`;
}

/** 总分档位（20–100）：≥ 80 高、≥ 60 中、其余低——只决定颜色，不是结论。 */
export function scoreBand(total: number): 'high' | 'mid' | 'low' {
  if (!Number.isFinite(total)) return 'low';
  return total >= 80 ? 'high' : total >= 60 ? 'mid' : 'low';
}
