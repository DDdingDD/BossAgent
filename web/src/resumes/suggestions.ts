// 建议审阅的纯逻辑（PRD F-07-02 / F-07-03）：本地未保存的改动 → PUT 请求体、可接受性判断、风险色调、
// 对话来源定位。服务端规则在 backend `evidence::review_decisions` / `rebind`，这里的判断只用于按钮禁用与提示，
// 最终以服务端返回为准。Vitest 在 node 环境直接测试。

import { ApiError } from '../api';
import { toolBaseName } from '../agent/toolSummary';
import type { ToolRun } from '../hooks/useAgentStream';
import { LABEL_MAX_CHARS } from '../profile/display';
import type { DecisionInput, JobBrief, ProfileItem, SuggestionDecision, SuggestionItem, SuggestionView } from '../types';
import { isRecord } from '../util';

export const SAVE_SUGGESTIONS_TOOL = 'save_resume_suggestions';
/** 与服务端 `EDITED_TEXT_MAX_CHARS` 一致。 */
export const EDITED_TEXT_MAX_CHARS = 2000;

/** 与服务端 `normalize_text` 一致：CRLF / CR → LF，去首尾空白；文本哈希不随换行风格变化。 */
export function normalizeText(text: string): string {
  return text.replace(/\r\n?/g, '\n').trim();
}

/** 界面引用：优先服务端的 `ref`（`S<n>`），缺失时按编号拼。 */
export function itemRef(item: Pick<SuggestionItem, 'ref' | 'suggestion_item_id'>): string {
  return item.ref || `S${item.suggestion_item_id}`;
}

export type RiskTone = 'ok' | 'warn' | 'bad';

/** 风险徽标色调：safe 绿、needs_confirmation 黄、avoid 红（未知值按待确认处理）。 */
export function riskTone(risk: string): RiskTone {
  if (risk === 'safe') return 'ok';
  if (risk === 'avoid') return 'bad';
  return 'warn';
}

/** 不能接受的原因；与服务端 `evaluation_valid` / `check_approvable` 的拒绝分支一一对应。 */
export type ApproveBlocker = 'avoid' | 'no_binding' | 'not_safe' | 'text_changed';

/** 一条建议在本地的未保存改动：`decision` 只记用户明确点过的决定；改了文本的条目由 [`effectiveDecision`] 回到待定。 */
export interface LocalChange {
  decision?: SuggestionDecision;
  edited_text?: string;
}

/** 本地编辑文本与服务端生效文本不同。 */
export function textTouched(item: SuggestionItem, change: LocalChange | undefined): boolean {
  return change?.edited_text !== undefined && normalizeText(change.edited_text) !== normalizeText(item.effective_text);
}

/** 界面显示 / 保存用的决定：改了文本的条目回到待定（评估已过期，须重新绑定；已拒绝的保持拒绝）。 */
export function effectiveDecision(item: SuggestionItem, change?: LocalChange): SuggestionDecision {
  const decision = change?.decision ?? item.decision;
  if (textTouched(item, change) && decision !== 'rejected') return 'pending';
  return decision;
}

/** 当前生效文本（含本地未保存的编辑）。 */
export function effectiveText(item: SuggestionItem, change?: LocalChange): string {
  return change?.edited_text ?? item.effective_text;
}

/** 服务端已保存的编辑文本与 Agent 原文不同。 */
export function isEdited(item: SuggestionItem): boolean {
  return item.edited_text !== null && normalizeText(item.edited_text) !== normalizeText(item.suggestion);
}

/** 界面上是否显示「已编辑」：服务端保存过编辑，或本地改了文本。 */
export function showsEdited(item: SuggestionItem, change?: LocalChange): boolean {
  return isEdited(item) || textTouched(item, change);
}

/**
 * 用户在编辑框里保存文本：回到服务端生效文本 = 撤回编辑（只剩用户明确点过的决定）；
 * 否则记下编辑文本（是否可接受由 [`approveBlocker`] 判断）。
 */
export function editChange(item: SuggestionItem, change: LocalChange | undefined, text: string): LocalChange | undefined {
  if (normalizeText(text) === normalizeText(item.effective_text)) {
    return change?.decision === undefined ? undefined : { decision: change.decision };
  }
  return { ...change, edited_text: text };
}

/**
 * 现在能否点「接受」：已接受的不再拦；`avoid` 永远不行；没有绑定 / 风险非 safe 要先重新绑定或确认属实；
 * 文本在评估后改过（服务端 `approvable=false`，或本地改了还没保存）要先重新绑定。
 */
export function approveBlocker(item: SuggestionItem, change?: LocalChange): ApproveBlocker | null {
  if (effectiveDecision(item, change) === 'approved') return null;
  if (item.risk === 'avoid') return 'avoid';
  if (item.profile_item_ids.length === 0) return 'no_binding';
  if (item.risk !== 'safe') return 'not_safe';
  if (!item.approvable || textTouched(item, change)) return 'text_changed';
  return null;
}

/**
 * 一条的 PUT 输入：决定按 [`effectiveDecision`]；**有已保存的编辑时总是带上 `edited_text`**（省略即清除编辑）；
 * 文本清空 = 放弃编辑回到 Agent 原文。没有需要保存的变化 → null。
 */
export function decisionInput(item: SuggestionItem, change: LocalChange | undefined): DecisionInput | null {
  if (!change) return null;
  const decision = effectiveDecision(item, change);
  const text = normalizeText(change.edited_text ?? item.edited_text ?? '');
  const decisionChanged = decision !== item.decision;
  const textChanged = change.edited_text !== undefined && text !== normalizeText(item.edited_text ?? '');
  if (!decisionChanged && !textChanged) return null;
  const input: DecisionInput = { item_id: item.suggestion_item_id, decision };
  if (text) input.edited_text = text;
  return input;
}

/** 整单保存的请求体；没有改动 → null（服务端拒绝空数组）。 */
export function decisionsToSave(view: SuggestionView, changes: Record<number, LocalChange>): DecisionInput[] | null {
  const inputs = view.items.map((item) => decisionInput(item, changes[item.suggestion_item_id])).filter((i): i is DecisionInput => i !== null);
  return inputs.length ? inputs : null;
}

export interface SavedSuggestion {
  suggestionId: number;
  jobId: number;
  /** 岗位卡片（提示文案用）；缺失时为 null。 */
  job: Pick<JobBrief, 'title' | 'company'> | null;
}

/** 一次成功落库的 `save_resume_suggestions`：`data` 即 `SuggestionView`，取 `id` / `job_id` / `job`。其他工具、预览、失败、执行中 → null。 */
export function savedSuggestionFromRun(run: ToolRun | undefined): SavedSuggestion | null {
  if (!run || run.status !== 'done' || toolBaseName(run.toolName) !== SAVE_SUGGESTIONS_TOOL) return null;
  const data = run.envelope?.ok ? run.envelope.data : undefined;
  if (!isRecord(data)) return null;
  const { id, job_id: jobId, job } = data;
  if (typeof id !== 'number' || typeof jobId !== 'number') return null;
  const card = isRecord(job) && typeof job.title === 'string' && typeof job.company === 'string' ? { title: job.title, company: job.company } : null;
  return { suggestionId: id, jobId, job: card };
}

/** 保存过这份草案的最后一次工具调用的 `toolCallId`（对话来源档案项的 `message_id`）；找不到 → null。 */
export function toolCallIdForSuggestion(runs: Record<string, ToolRun>, suggestionId: number): string | null {
  let match: string | null = null;
  for (const [toolCallId, run] of Object.entries(runs)) {
    if (savedSuggestionFromRun(run)?.suggestionId === suggestionId) match = toolCallId;
  }
  return match;
}

/** 对话来源档案项的 `source_ref`（服务端要求非空 `pi_session_id` 与 `message_id`）；定位不到 → null。 */
export function conversationSourceRef(
  sessionId: string | null | undefined,
  toolCallId: string | null | undefined,
  trace: { suggestion_id: number; item_id: number } | null = null,
): Record<string, unknown> | null {
  if (!sessionId || !toolCallId) return null;
  return { pi_session_id: sessionId, message_id: toolCallId, ...(trace ?? {}) };
}

export interface ConversationSource {
  sessionId: string;
  toolCallId: string;
}

/** 对话来源档案项的定位（`source_ref.pi_session_id` / `message_id`，与服务端一致：空白串视为缺失）；不是对话来源或缺 id → null。 */
export function conversationSourceOf(item: Pick<ProfileItem, 'source' | 'source_ref'>): ConversationSource | null {
  if (item.source !== 'conversation' || !isRecord(item.source_ref)) return null;
  const id = (value: unknown): string | null => (typeof value === 'string' && value.trim() ? value : null);
  const sessionId = id(item.source_ref.pi_session_id);
  const toolCallId = id(item.source_ref.message_id);
  return sessionId && toolCallId ? { sessionId, toolCallId } : null;
}

/** 草案已被重新生成（409 `REV_CONFLICT`）：需要重新载入，本地改动作废。 */
export function isRevisionConflict(error: unknown): error is ApiError {
  return error instanceof ApiError && error.status === 409 && error.code === 'REV_CONFLICT';
}

/** 服务端拒绝审阅时指出的问题条目（`details.item_id`）；没有 → null。 */
export function errorItemId(error: unknown): number | null {
  if (!(error instanceof ApiError) || !isRecord(error.details)) return null;
  const { item_id } = error.details;
  return typeof item_id === 'number' ? item_id : null;
}

/** 技能命令（Pi 1.6 的 `/skill:` 展开等价于发送 SKILL.md 正文；技能正文也已由扩展内联进系统提示）。 */
export const TAILOR_RESUME_PROMPT = '/skill:tailor-resume';

/** 审阅完成后请 Agent 生成定制简历 = tailor-resume 的流程 B（它会先重新读取审阅结果）。 */
export function tailorResumePrompt(jobId: number): string {
  return `${TAILOR_RESUME_PROMPT} 审阅已完成，请为岗位 #${jobId} 生成定制简历`;
}

/** 对话来源新项的预填：类型 / 标题 / 详情与来源定位（`{pi_session_id, message_id, …}`）。 */
export interface ConversationPreset {
  kind: string;
  label: string;
  detail: Record<string, unknown>;
  source_ref: Record<string, unknown>;
}

/**
 * 「我确认这段经历属实」的预填（PRD F-07-04）：成就类、标题取 JD 原文（压成一行、≤ 200 字）、详情放生效文本；
 * 用户可在编辑器里改类型与内容。保存后该项被确认并用它重新绑定这条建议。
 */
export function factPreset(item: SuggestionItem, sourceRef: Record<string, unknown>): ConversationPreset {
  const label = (item.jd_quote || item.suggestion).replace(/\s+/g, ' ').trim();
  return {
    kind: 'achievement',
    label: [...label].slice(0, LABEL_MAX_CHARS).join(''),
    detail: { text: item.effective_text },
    source_ref: sourceRef,
  };
}
