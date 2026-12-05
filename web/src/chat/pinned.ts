// 聊天固定岗位（PRD F-04-08 / §4.4；ARCH §7.9）：固定岗位随每条用户消息下发——UI 在消息末尾追加引用行
// `[岗位 #id] 公司 · 职位 · 城市 · 薪资`，同时把 `pinned_job_id` 作为结构化参数传给 `POST /api/agent/prompt`
// （服务端校验岗位属于 Agent 当前方向，否则 404 且不下发）。渲染用户气泡时再把这一行拆出来显示为小标签。
// Vitest 在 node 环境直接测试。

import { ApiError } from '../api';
import type { JobBrief } from '../types';

/** 固定到对话的岗位卡片（抽屉 / 编辑器传来的 `JobBrief`）。 */
export type PinnedJob = JobBrief;

/** `公司 · 职位 · 城市 · 薪资`，空值跳过。 */
export function jobLabel(job: Pick<JobBrief, 'company' | 'title' | 'city' | 'salary_text'>): string {
  return [job.company, job.title, job.city, job.salary_text]
    .filter((part) => part.trim() !== '')
    .join(' · ');
}

/** 追加在用户消息末尾的引用行（技能据此识别岗位）。 */
export function pinnedLine(job: PinnedJob): string {
  return `[岗位 #${job.id}] ${jobLabel(job)}`;
}

/** 发给 Agent 的完整消息：正文（去尾部空白）+ 空行 + 岗位引用行。 */
export function withPinnedLine(message: string, job: PinnedJob): string {
  return `${message.trimEnd()}\n\n${pinnedLine(job)}`;
}

export interface SplitPinned {
  id: number;
  /** 岗位卡片文字（引用行去掉 `[岗位 #id] ` 的部分）。 */
  label: string;
  /** 正文（去掉引用行与尾部空白）。 */
  body: string;
}

const PINNED_LINE_RE = /^\[岗位 #(\d+)\] (\S.*)$/;

/**
 * 拆出消息末尾的岗位引用行（与 [`withPinnedLine`] 的输出对应）；没有正文或末行不是引用行 → null。
 * 正文里出现的 `[岗位 #…]` 不受影响：只看最后一行。
 */
export function splitTrailingPinned(text: string): SplitPinned | null {
  const trimmed = text.trimEnd();
  const index = trimmed.lastIndexOf('\n');
  const match = PINNED_LINE_RE.exec(index === -1 ? trimmed : trimmed.slice(index + 1));
  if (!match) return null;
  const body = (index === -1 ? '' : trimmed.slice(0, index)).trimEnd();
  if (body === '') return null;
  return { id: Number(match[1]), label: match[2], body };
}

/** `POST /api/agent/prompt` 因固定岗位不在 Agent 当前方向（或已不存在）被拒（404）：提示并取消固定。 */
export function isPinnedRejected(error: unknown): error is ApiError {
  return error instanceof ApiError && error.status === 404;
}
