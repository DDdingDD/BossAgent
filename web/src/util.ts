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

/**
 * `Content-Disposition: attachment; filename="…"` 里的文件名：去掉路径分隔符与控制字符；
 * 头缺失、为空或只剩 `.` / `..` 时用 `fallback`（只认 `filename=`，不认 RFC 5987 的 `filename*=`）。
 */
export function attachmentFilename(disposition: string | null | undefined, fallback: string): string {
  const match = /filename\s*=\s*(?:"([^"]*)"|([^;]+))/i.exec(disposition ?? '');
  // 未加引号或单引号的值也接受（先去掉首尾单引号）
  const name = (match?.[1] ?? match?.[2] ?? '').trim().replace(/^'+|'+$/g, '').replace(/[\\/]/g, '_').replace(/[\u0000-\u001f]/g, '').trim();
  return name && name !== '.' && name !== '..' ? name : fallback;
}

/** 本地时区的 `YYYYMMDD-HHMMSS`（下载文件名里的时间戳，与后端诊断包命名一致）。 */
export function localFileStamp(date = new Date()): string {
  const pad = (value: number, width: number) => String(value).padStart(width, '0');
  return `${pad(date.getFullYear(), 4)}${pad(date.getMonth() + 1, 2)}${pad(date.getDate(), 2)}-${pad(date.getHours(), 2)}${pad(date.getMinutes(), 2)}${pad(date.getSeconds(), 2)}`;
}
