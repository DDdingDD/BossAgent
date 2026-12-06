// 工具卡片的一行摘要（纯函数，Vitest 在 node 环境直接测试）：从工具名 / 参数 / BossAgent 信封里提取「做了什么」，
// 让对话里的 M2 / M3 / M4 / M5 工具调用一眼可读（解析简历档案 → 写入 N 项、保存岗位评估 × N、保存建议草案 × N、发消息 → 待核对、提交面试报告 → 总分 …）。
// 预览态直接用服务端预览标题（与确认卡片同一句）；执行后按 data 的计数本地化；读工具只报版本 / 条数。

import { actionLabelKey, outcomeLabelKey } from '../messaging/write';
import type { ToolEnvelope } from '../types';
import { isRecord } from '../util';
import type { TranslateFn } from './ready';

export interface ToolSummaryInput {
  toolName: string;
  status: 'running' | 'done' | 'error';
  args?: unknown;
  envelope?: ToolEnvelope;
}

const MCP_NAME = /^mcp__([^_]+)__(.+)$/;

/** `mcp__bossagent__get_profile` → `get_profile`；不是本工具集的名字原样返回。 */
export function toolBaseName(name: string): string {
  const match = MCP_NAME.exec(name);
  return match ? match[2] : name;
}

/** `mcp__bossagent__get_profile` → `bossagent · get_profile`。 */
export function displayToolName(name: string): string {
  const match = MCP_NAME.exec(name);
  return match ? `${match[1]} · ${match[2]}` : name;
}

function field(record: unknown, key: string): unknown {
  return isRecord(record) ? record[key] : undefined;
}

function numberOf(value: unknown): number | null {
  return typeof value === 'number' && Number.isFinite(value) ? value : null;
}

/** 数组字段的长度；缺失或不是数组 → null。 */
function lengthOf(record: unknown, key: string): number | null {
  const value = field(record, key);
  return Array.isArray(value) ? value.length : null;
}

function textOf(value: unknown): string | null {
  return typeof value === 'string' && value.trim() ? value.trim() : null;
}

/** 需要确认的预览信封里的标题（如「解析简历档案 → 新增 12 项」）；不是预览 → null。 */
function previewTitle(envelope: ToolEnvelope | undefined): string | null {
  if (!envelope || envelope.requiresConfirmation !== true) return null;
  return textOf(field(envelope.preview, 'title'));
}

export function toolSummary(input: ToolSummaryInput, t: TranslateFn): string | null {
  const title = previewTitle(input.envelope);
  // 两阶段预览是 is_error 结果（status 'error'）：摘要用服务端预览标题，真正的失败不出摘要
  if (input.status === 'error') return title;
  const base = toolBaseName(input.toolName);
  // 执行后的数据（`ok: true`）；预览信封的 data 为空
  const data = input.envelope?.ok ? input.envelope.data : undefined;
  switch (base) {
    case 'upsert_profile_items': {
      if (title) return title;
      const created = lengthOf(data, 'created');
      const updated = lengthOf(data, 'updated');
      return created === null && updated === null ? null : t('tool.summary.upsertDone', { n: (created ?? 0) + (updated ?? 0) });
    }
    case 'confirm_profile_items': {
      if (title) return title;
      const confirmed = numberOf(field(data, 'confirmed'));
      return confirmed === null ? null : t('tool.summary.confirmDone', { n: confirmed });
    }
    case 'get_resume': {
      // 文本模式的版本在 data.resume.version；meta 模式的 data 本身就是 ResumeView
      const version = numberOf(field(field(data, 'resume'), 'version')) ?? numberOf(field(data, 'version')) ?? numberOf(field(input.args, 'version'));
      return version === null ? t('tool.summary.getResume') : t('tool.summary.getResumeVersion', { version });
    }
    case 'get_profile': {
      const n = lengthOf(data, 'items');
      return n === null ? t('tool.summary.getProfile') : t('tool.summary.getProfileCount', { n });
    }
    case 'list_candidates': {
      const n = lengthOf(data, 'items');
      return n === null ? t('tool.summary.listCandidates') : t('tool.summary.listCandidatesCount', { n });
    }
    case 'set_candidate_status': {
      if (title) return title;
      const status = textOf(field(data, 'status')) ?? textOf(field(input.args, 'status'));
      return status ? t('tool.summary.setCandidate', { status: t(`jobs.candidate.status.${status}`, { defaultValue: status }) }) : null;
    }
    case 'save_job_assessments': {
      if (title) return title;
      // 执行中只能报提交的条数；执行后报实际写入的条数（被拒的项不计）
      const n = lengthOf(data, 'saved') ?? lengthOf(input.args, 'assessments');
      return n === null ? null : t('tool.summary.saveAssessments', { n });
    }
    case 'save_resume_suggestions': {
      if (title) return title;
      // 执行中只能报提交的条数；执行后 data 即 SuggestionView（items 为本版本全部条目）
      const n = lengthOf(data, 'items') ?? lengthOf(input.args, 'items');
      return n === null ? null : t('tool.summary.saveSuggestions', { n });
    }
    case 'get_resume_suggestions': {
      // 该岗位还没有草案时 data 为 null
      if (input.envelope?.ok && data === null) return t('tool.summary.getSuggestionsNone');
      const version = numberOf(field(data, 'revision'));
      return version === null ? t('tool.summary.getSuggestions') : t('tool.summary.getSuggestionsVersion', { version, n: lengthOf(data, 'items') ?? 0 });
    }
    case 'save_tailored_resume': {
      if (title) return title;
      const n = lengthOf(data, 'blocks') ?? lengthOf(input.args, 'content_blocks');
      return n === null ? null : t('tool.summary.saveTailoredResume', { n });
    }
    case 'list_tailored_resumes': {
      // data 即 TailoredSummary[]（不是分页对象）
      const list = input.envelope?.ok && Array.isArray(data) ? data : null;
      return list === null ? t('tool.summary.listTailoredResumes') : t('tool.summary.listTailoredResumesCount', { n: list.length });
    }
    case 'get_tailored_resume': {
      const version = numberOf(field(data, 'revision'));
      return version === null ? t('tool.summary.getTailoredResume') : t('tool.summary.getTailoredResumeVersion', { version });
    }
    case 'get_conversation': {
      // 该岗位在平台上还没有会话时 data 为 null
      if (input.envelope?.ok && data === null) return t('tool.summary.getConversationNone');
      const n = lengthOf(data, 'messages');
      return n === null ? t('tool.summary.getConversation') : t('tool.summary.getConversationCount', { n });
    }
    case 'list_conversations': {
      const n = lengthOf(data, 'items');
      return n === null ? t('tool.summary.listConversations') : t('tool.summary.listConversationsCount', { n });
    }
    case 'list_interviews': {
      const n = lengthOf(data, 'items');
      return n === null ? t('tool.summary.listInterviews') : t('tool.summary.listInterviewsCount', { n });
    }
    case 'get_interview': {
      const n = lengthOf(data, 'messages');
      return n === null ? t('tool.summary.getInterview') : t('tool.summary.getInterviewCount', { n });
    }
    case 'create_interview': {
      if (title) return title;
      // 执行中只能报方案的题量；执行后 data 即 InterviewDetail
      const n = numberOf(field(data, 'question_target')) ?? numberOf(field(input.args, 'question_target'));
      return n === null ? null : t('tool.summary.createInterview', { n });
    }
    case 'finish_interview': {
      if (title) return title;
      // 总分由服务端按方案权重计算，只在执行后的 data 里
      const score = numberOf(field(data, 'total_score'));
      return score === null ? null : t('tool.summary.finishInterview', { score });
    }
    case 'send_greeting':
    case 'send_message':
    case 'exchange_wechat': {
      if (title) return title;
      // 执行中（尚无 data）只报动作；执行后报结论（已核验 / 已打过招呼 / 待核对 …），不把 unverified 说成已送达
      const action = t(actionLabelKey(base), { defaultValue: base });
      const status = textOf(field(data, 'status'));
      return status ? t('tool.summary.writeDone', { action, status: t(outcomeLabelKey(status), { defaultValue: status }) }) : t('tool.summary.writeAction', { action });
    }
    default:
      return null;
  }
}
