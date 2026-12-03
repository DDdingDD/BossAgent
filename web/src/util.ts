// 渲染进程通用小工具：类型守卫、时间格式、消息文本提取。

import type { ContentBlock, PiMessage } from './types';

export function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null;
}

/** ISO 时间 → 本地短格式；解析失败原样返回。 */
export function formatTime(iso: string | null | undefined): string {
  if (!iso) return '-';
  const date = new Date(iso);
  if (Number.isNaN(date.getTime())) return iso;
  return date.toLocaleString();
}

/** 用户消息 / 文本块的纯文本（content 为字符串或块数组）。 */
export function messageText(content: string | ContentBlock[] | undefined): string {
  if (!content) return '';
  if (typeof content === 'string') return content;
  return content
    .map((block) => (block.type === 'text' ? String(block.text ?? '') : ''))
    .join('');
}

/** 紧凑单行摘要（卡片标题 / 列表用）。 */
export function summarize(text: string, max = 80): string {
  const folded = text.replace(/\s+/g, ' ').trim();
  return folded.length > max ? `${folded.slice(0, max)}…` : folded;
}

export function prettyJson(value: unknown): string {
  try {
    return JSON.stringify(value, null, 2);
  } catch {
    return String(value);
  }
}

/** 判断消息是否为中断生成（stopReason 或 aborted 标记）。 */
export function isAbortedMessage(message: PiMessage): boolean {
  return message.stopReason === 'aborted' || message.errorMessage?.toLowerCase().includes('abort') === true;
}

export function safeJsonParse(text: string): unknown {
  try {
    return JSON.parse(text);
  } catch {
    return undefined;
  }
}
