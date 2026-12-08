// 确认卡片的展示模型（M6，PRD F-04-03；纯函数，不依赖 React，Vitest 在 node 环境直接测试）：把票据的服务端预览
// `{ action, title, target, params, impact, warnings[, items] }` 整理成「一句摘要 + 目标行 + 关键字段 + 逐项列表 + 其余原始参数」。
// 摘要与字段名按动作在前端本地化；影响、警告与逐项内容是服务端文案，原样显示。实际写入条数、总分、覆盖 / 重新生成这类
// 只有服务端掌握的事实不出现在前端拼的句子里：要么留在服务端句子里，要么标题直接用服务端的
// （set_candidate_status / upsert_profile_items / save_resume_suggestions / save_tailored_resume / finish_interview 不改写标题）。
// 预览的键集由 Rust `mcp::preview_contract` 在出票前核对（平台写三个动作除外，它们由 PlatformWriteCard 渲染），两边要一起改。

import type { TranslateFn } from '../agent/ready';
import { interviewDifficultyLabel, interviewModeLabel } from '../interviews/config';
import type { Tone } from '../messaging/write';
import type { Ticket, TicketStatus } from '../types';

/** 卡片认识的写动作（与 Rust `mcp::preview_contract::ACTIONS` 同一张表）。 */
export const KNOWN_ACTIONS: readonly string[] = [
  'create_project',
  'update_project_config',
  'request_login',
  'start_collection',
  'set_candidate_status',
  'save_job_assessments',
  'upsert_profile_items',
  'confirm_profile_items',
  'save_resume_suggestions',
  'save_tailored_resume',
  'create_interview',
  'finish_interview',
];

/** 票据对外的阶段：`pending` / `approved` 的票据过了 `expires_at` 即视为 `expired`（服务端不另存这个状态）。 */
export type TicketPhase = TicketStatus;

/** 由状态与剩余秒数得出阶段；`remaining = null`（过期时间无法解析）按未过期处理。 */
export function ticketPhase(status: TicketStatus, remaining: number | null): TicketPhase {
  if (status === 'expired') return 'expired';
  if ((status === 'pending' || status === 'approved') && remaining === 0) return 'expired';
  return status;
}

/** 仍待用户处理（pending 且未过期）的票据数：侧栏「对话」徽标用。 */
export function pendingConfirmationCount(tickets: readonly Pick<Ticket, 'status' | 'expires_at'>[], now: number): number {
  return tickets.filter((ticket) => {
    const at = Date.parse(ticket.expires_at);
    return ticketPhase(ticket.status, Number.isNaN(at) ? null : Math.max(0, Math.floor((at - now) / 1000))) === 'pending';
  }).length;
}

export interface TicketTag {
  text: string;
  tone: Tone;
}

/** 一行目标说明（所在方向、来源简历）。 */
export interface TicketTargetLine {
  label: string;
  value: string;
}

/** 一个关键字段（标签本地化，值已格式化）。 */
export interface TicketField {
  /** 稳定的行内标识（参数键）。 */
  key: string;
  label: string;
  value: string;
}

/** 逐项列表里的一行（岗位评估、档案项、建议、内容块、评估维度）。 */
export interface TicketRow {
  key: string;
  title: string;
  tags: TicketTag[];
  note: string | null;
}

export interface TicketSummary {
  action: string;
  /** 动作是否已登记；未登记的卡片把动作名与原始 target / params 原样显示。 */
  known: boolean;
  headline: string;
  /** 岗位类预览：可点击的岗位 id（`target.job_id`，缺省回退票据的岗位作用域）。 */
  jobId: number | null;
  /** 岗位一行：公司 · 职位 · 薪资。 */
  jobLabel: string;
  targets: TicketTargetLine[];
  fields: TicketField[];
  rows: TicketRow[];
  /** 没被摘要 / 字段 / 列表消费掉的原始参数；null = 没有其余参数。 */
  rest: Record<string, unknown> | null;
}

const RISK_TONE: Record<string, Tone> = { safe: 'ok', needs_confirmation: 'warn', avoid: 'bad' };
/** 评估结论的色调：预览里给的是服务端标签（推荐 / 可看 / 不建议），同时认原值以兼顾大小写。 */
const VERDICT_TONE: Record<string, Tone> = { recommend: 'ok', 推荐: 'ok', review: 'accent', 可看: 'accent', skip: 'muted', 不建议: 'muted' };

export function summarizeTicket(ticket: Ticket, t: TranslateFn): TicketSummary {
  const { action } = ticket;
  // 预览按松散对象读取：契约由服务端核对，这里的读取对缺键 / 错型一律容错
  const preview: Record<string, unknown> = isRecord(ticket.preview) ? ticket.preview : {};
  const target = isRecord(preview.target) ? preview.target : {};
  const params = isRecord(preview.params) ? preview.params : {};
  const serverTitle = text(preview.title);
  const summary: TicketSummary = {
    action,
    known: KNOWN_ACTIONS.includes(action),
    headline: serverTitle ?? action,
    jobId: num(target.job_id) ?? (typeof ticket.job_id === 'number' ? ticket.job_id : null),
    jobLabel: jobLabel(target),
    targets: [],
    fields: [],
    rows: [],
    rest: null,
  };
  // 新方向的 `target.name` 是要创建的方向名，不是「所在方向」
  if (action !== 'create_project') {
    const name = text(target.name);
    if (name) summary.targets.push({ label: t('chat.card.project'), value: name });
  }
  const addField = (key: string, label: string, value: string | null) => {
    if (value !== null) summary.fields.push({ key, label, value });
  };
  // 行 key 带上在列表里的序号：同一批里可能出现同名条目
  const addRows = (items: unknown, toRow: (row: Record<string, unknown>, index: number) => TicketRow) => {
    (arrayOf(items) ?? []).forEach((item, index) => {
      const row = toRow(isRecord(item) ? item : {}, index);
      summary.rows.push({ ...row, key: `${summary.rows.length}:${row.key}` });
    });
  };
  const rest = (consumed: readonly string[]) => {
    const left = Object.fromEntries(Object.entries(params).filter(([key]) => !consumed.includes(key)));
    return Object.keys(left).length === 0 ? null : left;
  };

  switch (action) {
    case 'create_project': {
      const name = text(target.name) ?? text(params.name);
      if (name) summary.headline = t('chat.card.summary.createProject', { name });
      summary.rest = rest(['name']);
      break;
    }
    case 'update_project_config':
    case 'start_collection': {
      summary.headline = t(action === 'start_collection' ? 'chat.card.summary.startCollection' : 'chat.card.summary.updateConfig');
      addField('keywords', t('collectConfig.keywords'), listOf(params.keywords, t));
      addField('cities', t('collectConfig.cities'), cityList(params.cities, t));
      addField('filters', t('collectConfig.filters'), filterSummary(params.filters, t));
      addField('min_salary', t('collectConfig.minSalary'), salaryText(params.min_salary, t));
      const limits = isRecord(params.limits) ? params.limits : {};
      addField('limits.new_job_target', t('collectConfig.newJobTarget'), scalarText(limits.new_job_target, t));
      addField('limits.max_jobs', t('collectConfig.maxJobs'), scalarText(limits.max_jobs, t));
      addField('limits.max_scrolls', t('collectConfig.maxScrolls'), scalarText(limits.max_scrolls, t));
      const blacklist = isRecord(params.blacklist) ? params.blacklist : {};
      addField('blacklist.keywords', t('collectConfig.blacklistKeywords'), listOf(blacklist.keywords, t));
      addField('blacklist.companies', t('collectConfig.blacklistCompanies'), listOf(blacklist.companies, t));
      // 筛选条件只报项数：代码 → 名称要靠采集元数据，原始值留在「其余参数」里供核对
      summary.rest = rest(['keywords', 'cities', 'min_salary', 'limits', 'blacklist']);
      break;
    }
    case 'request_login': {
      summary.headline = t('chat.card.summary.requestLogin');
      summary.rest = rest([]);
      break;
    }
    case 'set_candidate_status': {
      const status = text(params.status);
      addField('status', t('jobs.candidate.statusLabel'), status ? t(`jobs.candidate.status.${status}`, { defaultValue: status }) : null);
      addField('note', t('jobs.candidate.note'), params.note === undefined || params.note === null ? null : scalarText(params.note, t));
      summary.rest = rest(['job_id', 'status', 'note']);
      break;
    }
    case 'save_job_assessments': {
      // 逐项只列将通过的条目；被拒的条目在警告里
      const n = countOf(preview.items, params.assessments);
      if (n !== null) summary.headline = t('chat.card.summary.saveAssessments', { n });
      addRows(preview.items, (row, index) => {
        const verdict = text(row.verdict) ?? '';
        return {
          key: keyOf(row.job_id, index),
          title: jobTitle(row) ?? `#${keyOf(row.job_id, index)}`,
          tags: [...(verdict ? [tag(verdict, VERDICT_TONE[verdict] ?? 'accent')] : []), ...refTags(row.covered)],
          note: null,
        };
      });
      summary.rest = rest([]);
      break;
    }
    case 'upsert_profile_items': {
      // 标题用服务端的：里面的项数是去掉跳过项之后真正会写入的数
      const file = text(target.file_name);
      const version = num(target.resume_version);
      if (file) summary.targets.push({ label: t('chat.card.sourceResume'), value: version === null ? file : t('chat.card.resumeVersion', { name: file, version }) });
      addRows(params.items, (row, index) => ({
        key: keyOf(row.label, index),
        title: text(row.label) ?? `#${index}`,
        tags: kindTag(row.kind, 'resume.items.kind', t),
        note: text(row.source_quote),
      }));
      summary.rest = rest(['resume_id']);
      break;
    }
    case 'confirm_profile_items': {
      const n = countOf(preview.items, params.ids);
      if (n !== null) summary.headline = t('chat.card.summary.confirmItems', { n });
      addRows(preview.items, (row, index) => ({
        key: keyOf(row.ref, index),
        title: text(row.label) ?? `#${index}`,
        tags: kindTag(row.kind, 'resume.items.kind', t),
        note: text(row.ref),
      }));
      summary.rest = rest(['ids']);
      break;
    }
    case 'save_resume_suggestions': {
      // 标题用服务端的（保存 / 重新生成 × 条数）
      addRows(preview.items, (row, index) => {
        const act = text(row.action);
        const risk = text(row.risk);
        const tags: TicketTag[] = [];
        if (act) tags.push(tag(t(`resume.review.action.${act}`, { defaultValue: text(row.action_label) ?? act })));
        if (risk) tags.push(tag(t(`resume.review.risk.${risk}`, { defaultValue: text(row.risk_label) ?? risk }), RISK_TONE[risk] ?? 'warn'));
        return { key: keyOf(row.ref, index), title: text(row.suggestion) ?? `#${index}`, tags: dedupe(tags).concat(refTags(row.profile_refs)), note: text(row.jd_quote) };
      });
      summary.rest = rest(['job_id']);
      break;
    }
    case 'save_tailored_resume': {
      // 标题用服务端的（生成 / 覆盖）
      const suggestion = num(params.suggestion_id);
      const revision = num(params.suggestion_revision);
      addField('suggestion', t('chat.card.param.suggestion'), suggestion !== null && revision !== null ? t('chat.card.value.suggestion', { id: suggestion, revision }) : null);
      addRows(preview.items, (row, index) => {
        const tags = [...kindTag(row.kind, 'resume.tailored.kind', t), ...refTags(row.profile_refs)];
        const source = text(row.source_ref);
        if (source) tags.push(tag(source, 'accent'));
        return { key: keyOf(row.block_id, index), title: text(row.text) ?? `#${index}`, tags, note: text(row.block_id) };
      });
      summary.rest = rest(['job_id', 'suggestion_id', 'suggestion_revision']);
      break;
    }
    case 'create_interview': {
      const mode = text(params.mode);
      const difficulty = text(params.difficulty);
      const questionTarget = num(params.question_target);
      const modeLabel = mode ? interviewModeLabel(mode, t) : null;
      if (modeLabel && questionTarget !== null) summary.headline = t('chat.card.summary.createInterview', { mode: modeLabel, n: questionTarget });
      addField('mode', t('interviews.config.mode'), modeLabel);
      addField('difficulty', t('interviews.config.difficulty'), difficulty ? interviewDifficultyLabel(difficulty, t) : null);
      addField('question_target', t('interviews.config.target'), questionTarget !== null ? t('interviews.config.targetOption', { n: questionTarget }) : null);
      if (typeof params.based_on_resume === 'boolean') addField('based_on_resume', t('interviews.config.basedOnResume'), scalarText(params.based_on_resume, t));
      addRows(params.dimensions, (row, index) => {
        const weight = num(row.weight);
        return { key: keyOf(row.key, index), title: text(row.name) ?? `#${index}`, tags: weight !== null ? [tag(t('interviews.report.weightValue', { weight }))] : [], note: null };
      });
      // 模式与难度的服务端标签（`mode_label` / `difficulty_label`）已由前端按原值本地化，不再单独显示
      summary.rest = rest(['job_id', 'mode', 'mode_label', 'difficulty', 'difficulty_label', 'question_target', 'based_on_resume', 'dimensions']);
      break;
    }
    case 'finish_interview': {
      // 标题用服务端的：总分由服务端按方案权重算出，不取 Agent 报的数
      const score = num(params.total_score);
      const asked = num(params.asked);
      const answered = num(params.answered);
      addField('total_score', t('chat.card.param.totalScore'), score !== null ? t('interviews.report.scoreValue', { score, max: 100 }) : null);
      addField('answered', t('chat.card.param.answered'), asked !== null && answered !== null ? `${answered} / ${asked}` : null);
      addField('reviewed_questions', t('interviews.report.questionsTitle'), countText(params.reviewed_questions, t));
      addField('jd_gaps', t('interviews.report.jdGapsTitle'), countText(params.jd_gaps, t));
      addField('improvements', t('interviews.report.improvementsTitle'), countText(params.improvements, t));
      addField('resume_suggestions', t('interviews.report.resumeSuggestionsTitle'), countText(params.resume_suggestions, t));
      addRows(params.dimensions, (row, index) => {
        const value = num(row.score);
        const weight = num(row.weight);
        const tags: TicketTag[] = [];
        if (value !== null) tags.push(tag(t('interviews.report.scoreValue', { score: value, max: 5 }), 'accent'));
        if (weight !== null) tags.push(tag(t('interviews.report.weightValue', { weight })));
        return { key: keyOf(row.key, index), title: text(row.name) ?? `#${index}`, tags, note: text(row.comment) };
      });
      summary.rest = rest(['interview_id', 'total_score', 'asked', 'answered', 'dimensions', 'reviewed_questions', 'jd_gaps', 'improvements', 'resume_suggestions']);
      break;
    }
    default: {
      // 没登记的动作：标题、逐项与原始 target / params 原样显示，用户仍能核对后决定
      addRows(preview.items, (row, index) => {
        const labels = [row.ref, row.kind, row.verdict, row.action_label, row.risk_label].filter((value): value is string => typeof value === 'string' && value !== '');
        return {
          key: keyOf(row.ref ?? row.id, index),
          title: firstText(row.label, jobTitle(row), row.suggestion, row.text, row.name) ?? `#${index}`,
          tags: labels.map((label) => tag(label)).concat(refTags(row.covered), refTags(row.profile_refs)),
          note: firstText(row.jd_quote, row.source_quote, row.comment),
        };
      });
      const left = { ...(isRecord(preview.target) && Object.keys(preview.target).length > 0 ? { target: preview.target } : {}), ...params };
      summary.rest = Object.keys(left).length === 0 ? null : left;
      break;
    }
  }
  return summary;
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}

/** 非空字符串（去首尾空白）。 */
function text(value: unknown): string | null {
  return typeof value === 'string' && value.trim() !== '' ? value.trim() : null;
}

function firstText(...values: unknown[]): string | null {
  for (const value of values) {
    const found = text(value);
    if (found !== null) return found;
  }
  return null;
}

function num(value: unknown): number | null {
  return typeof value === 'number' && Number.isFinite(value) ? value : null;
}

function arrayOf(value: unknown): unknown[] | null {
  return Array.isArray(value) ? value : null;
}

/** 岗位卡片一行：公司 · 职位。 */
function jobTitle(row: Record<string, unknown>): string | null {
  const joined = [text(row.company), text(row.title)].filter(Boolean).join(' · ');
  return joined === '' ? null : joined;
}

/** 卡片顶部的岗位行：公司 · 职位 · 薪资（与置顶岗位行的写法一致，只是预览里没有城市）。 */
function jobLabel(target: Record<string, unknown>): string {
  return [text(target.company), text(target.title), text(target.salary_text)].filter(Boolean).join(' · ');
}

function tag(value: string, tone: Tone = 'muted'): TicketTag {
  return { text: value, tone };
}

/** 去掉重复文案的标签：位置取先出现的，色调取后出现的（风险的色调要盖过动作的）。 */
function dedupe(tags: TicketTag[]): TicketTag[] {
  const toneOf = new Map(tags.map((item) => [item.text, item.tone]));
  return tags
    .filter((item, index) => tags.findIndex((other) => other.text === item.text) === index)
    .map((item) => ({ text: item.text, tone: toneOf.get(item.text) ?? item.tone }));
}

function keyOf(value: unknown, index: number): string {
  if (typeof value === 'number') return String(value);
  return text(value) ?? `#${index}`;
}

/** 标量 → 展示文本：空串表示清空；布尔 → 是 / 否；其余（null、对象）不出字段。 */
function scalarText(value: unknown, t: TranslateFn): string | null {
  if (typeof value === 'string') return value.trim() || t('chat.card.cleared');
  if (typeof value === 'number') return Number.isFinite(value) ? String(value) : null;
  if (typeof value === 'boolean') return t(value ? 'common.yes' : 'common.no');
  return null;
}

/** 列表 → 本地化分隔符连接；空列表显示「无」；对象列表只报条数；不是数组 → 不出字段。 */
function listOf(value: unknown, t: TranslateFn): string | null {
  if (!Array.isArray(value)) return null;
  if (value.length === 0) return t('common.none');
  if (value.every((item) => typeof item === 'string' || typeof item === 'number')) return value.map(String).join(t('common.listSep'));
  return t('chat.card.value.itemCount', { n: value.length });
}

/** 城市：`{城市名: 城市码}` 对象（服务端规范化后的形态）或城市名数组。 */
function cityList(value: unknown, t: TranslateFn): string | null {
  if (isRecord(value)) return Object.keys(value).length === 0 ? t('common.none') : Object.keys(value).join(t('common.listSep'));
  return listOf(value, t);
}

/** 筛选条件只报设了几项：代码 → 名称的映射依赖码表元数据，具体值在「其余参数」里。 */
function filterSummary(value: unknown, t: TranslateFn): string | null {
  if (!isRecord(value)) return null;
  const set = Object.values(value).filter((item) => typeof item === 'string' && item !== '').length;
  return set === 0 ? t('collectConfig.any') : t('chat.card.value.filterCount', { n: set });
}

/** 最低薪资（K/月）：显式 null 或 0 = 不限；更新时没传则不出字段。 */
function salaryText(value: unknown, t: TranslateFn): string | null {
  if (value === undefined) return null;
  if (value === null || value === 0) return t('collectConfig.any');
  return scalarText(value, t);
}

/** 条数文案：数组取长度，数字（服务端已统计的条数）直接用。 */
function countText(value: unknown, t: TranslateFn): string | null {
  const n = Array.isArray(value) ? value.length : num(value);
  return n === null ? null : t('chat.card.value.itemCount', { n });
}

/** 第一个是数组的候选的长度；都不是数组 → null。 */
function countOf(...candidates: unknown[]): number | null {
  for (const candidate of candidates) {
    if (Array.isArray(candidate)) return candidate.length;
  }
  return null;
}

/** 档案项 / 内容块类型标签（`namespace` 是各自的类型词表；未知类型显示原值）。 */
function kindTag(kind: unknown, namespace: 'resume.items.kind' | 'resume.tailored.kind', t: TranslateFn): TicketTag[] {
  const value = text(kind);
  return value ? [tag(t(`${namespace}.${value}`, { defaultValue: value }), 'accent')] : [];
}

/** 档案项引用：服务端给的是 `[P-n]` 字符串；数字按同一格式补上。 */
function refTags(value: unknown): TicketTag[] {
  if (!Array.isArray(value)) return [];
  const out: TicketTag[] = [];
  for (const item of value) {
    if (typeof item === 'string' && item !== '') out.push(tag(item));
    else if (typeof item === 'number') out.push(tag(`[P-${item}]`));
  }
  return out;
}
