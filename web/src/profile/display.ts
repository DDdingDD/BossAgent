// 档案项的展示逻辑（纯函数，Vitest 在 node 环境直接测试）：
// - 详情按技能约定的形状（resources/skills/resume-match/SKILL.md「档案项规则」）压成几行可读文本；
// - 简历项的 `source_ref.start / end` 是原文的 UTF-8 **字节**偏移（Rust `locate_quote`），界面高亮前换算成 JS 下标；
// - 表单里的详情 JSON 必须是对象。

import type { ProfileItem } from '../types';
import { isRecord } from '../util';

export const PROFILE_KINDS = ['basic_info', 'skill', 'experience', 'project', 'education', 'cert', 'achievement', 'summary'] as const;
export type ProfileKindKey = (typeof PROFILE_KINDS)[number];

/** 熟练度（PRD §5.2），由低到高；服务端只接受这五个值。 */
export const PROFICIENCIES = ['了解', '熟悉', '掌握', '熟练', '精通'] as const;
/** 标题上限（Unicode 码点数），与服务端 `LABEL_MAX_CHARS` 一致。 */
export const LABEL_MAX_CHARS = 200;
/** 详情序列化后的上限（字节），与服务端 `DETAIL_MAX_BYTES` 一致。 */
export const DETAIL_MAX_BYTES = 8 * 1024;
/** 拆分的份数范围，与服务端 `SPLIT_PARTS` 一致。 */
export const SPLIT_PARTS = { min: 2, max: 10 } as const;

/** 首行里按约定顺序拼接的键（经历 / 项目 / 教育）。 */
const HEAD_KEYS = ['company', 'title', 'name', 'role', 'school', 'degree', 'major'];
/** 单独成行的键：`points` 逐条一行，`text` 一行；`years` 由界面按本地化文案单独渲染。 */
const LINE_KEYS = ['points', 'text', 'years'];

function scalarText(value: unknown): string {
  if (typeof value === 'string') return value.trim();
  if (typeof value === 'number' || typeof value === 'boolean') return String(value);
  return '';
}

/**
 * 详情的摘要行：已知键拼成首行（如「某公司 · 后端工程师 · 2019-07 – 2024-06」），`points` / `text` 逐行，
 * 其余键按 `key: value` 追加；空值忽略。形状不认识时退化为逐键展示，不会丢信息。
 */
export function detailLines(detail: Record<string, unknown> | null | undefined): string[] {
  if (!isRecord(detail)) return [];
  const head = HEAD_KEYS.map((key) => scalarText(detail[key])).filter(Boolean);
  const start = scalarText(detail.start);
  const end = scalarText(detail.end);
  const span = start && end ? `${start} – ${end}` : start || end;
  if (span) head.push(span);
  const lines = head.length > 0 ? [head.join(' · ')] : [];
  const points = Array.isArray(detail.points) ? detail.points.map(scalarText).filter(Boolean) : [];
  lines.push(...points);
  const text = scalarText(detail.text);
  if (text) lines.push(text);
  const known = new Set<string>([...HEAD_KEYS, ...LINE_KEYS, 'start', 'end']);
  for (const [key, value] of Object.entries(detail)) {
    if (known.has(key) || value === null || value === undefined || value === '') continue;
    const scalar = scalarText(value);
    lines.push(scalar ? `${key}: ${scalar}` : `${key}: ${JSON.stringify(value)}`);
  }
  return lines;
}

/** `detail.years`（基本信息的工作年限）；缺失或不是数字 → null。 */
export function detailYears(detail: Record<string, unknown> | null | undefined): number | null {
  const years = isRecord(detail) ? detail.years : undefined;
  return typeof years === 'number' && Number.isFinite(years) && years >= 0 ? years : null;
}

/** 表单里的详情文本 → 对象；不是合法 JSON、或根不是对象（含数组）→ null（服务端同样只接受对象）。 */
export function parseDetailJson(text: string): Record<string, unknown> | null {
  const trimmed = text.trim();
  if (!trimmed) return {};
  try {
    const parsed: unknown = JSON.parse(trimmed);
    return isRecord(parsed) && !Array.isArray(parsed) ? parsed : null;
  } catch {
    return null;
  }
}

function utf8Length(codePoint: number): number {
  if (codePoint < 0x80) return 1;
  if (codePoint < 0x800) return 2;
  if (codePoint < 0x10000) return 3;
  return 4;
}

/**
 * UTF-8 字节偏移 → JS 字符串下标（用于高亮 `source_ref.start / end`）。
 * 偏移落在字符中间时取其后最近的字符边界（服务端的偏移总在边界上，只有原文被截断时才会越界）；超出文本长度时取末尾。
 */
export function byteOffsetToIndex(text: string, byteOffset: number): number {
  let bytes = 0;
  let index = 0;
  for (const char of text) {
    if (bytes >= byteOffset) return index;
    const codePoint = char.codePointAt(0) ?? 0;
    bytes += utf8Length(codePoint);
    index += char.length;
  }
  return text.length;
}

/** 简历项的原文引用区间（已换算为 JS 下标）；不是简历项或偏移不合法 → null。 */
export function quoteRange(sourceRef: Record<string, unknown> | null | undefined, text: string): { start: number; end: number } | null {
  if (!isRecord(sourceRef) || typeof sourceRef.start !== 'number' || typeof sourceRef.end !== 'number') return null;
  if (!(sourceRef.end > sourceRef.start) || sourceRef.start < 0) return null;
  return { start: byteOffsetToIndex(text, sourceRef.start), end: byteOffsetToIndex(text, sourceRef.end) };
}

/** 来源摘要键：简历项带版本号；合并 / 拆分来源另算。 */
export function sourceKey(item: Pick<ProfileItem, 'source'>): 'resume' | 'manual' | 'conversation' {
  if (item.source === 'resume' || item.source === 'conversation') return item.source;
  return 'manual';
}
