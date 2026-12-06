import { describe, expect, it } from 'vitest';
import type { TranslateFn } from './ready';
import { displayToolName, toolBaseName, toolSummary } from './toolSummary';

/** 测试用翻译：返回键 + 插值，便于断言选了哪条文案；defaultValue 只是兜底，不参与输出（与 i18next 一致）。 */
const t: TranslateFn = (key, options) => {
  if (!options) return key;
  const { defaultValue: _default, ...rest } = options;
  return Object.keys(rest).length === 0 ? key : `${key} ${JSON.stringify(rest)}`;
};

/** 两阶段预览信封（ARCH §9.4）：`requiresConfirmation / confirmationId / preview` 在顶层；工具结果为 is_error → status 'error'。 */
const preview = (title: string) => ({
  ok: false,
  code: 'CONFIRMATION_REQUIRED',
  message: title,
  requiresConfirmation: true,
  confirmationId: 'c1',
  preview: { action: 'x', title, target: {}, params: {}, impact: '', warnings: [] },
});

describe('tool names', () => {
  it('strips the MCP prefix', () => {
    expect(toolBaseName('mcp__bossagent__get_profile')).toBe('get_profile');
    expect(toolBaseName('get_profile')).toBe('get_profile');
    expect(displayToolName('mcp__bossagent__get_profile')).toBe('bossagent · get_profile');
    expect(displayToolName('read')).toBe('read');
  });
});

describe('toolSummary', () => {
  it('uses the server preview title while confirmation is pending', () => {
    const envelope = preview('解析简历档案 → 新增 12 项');
    expect(toolSummary({ toolName: 'mcp__bossagent__upsert_profile_items', status: 'error', envelope }, t)).toBe('解析简历档案 → 新增 12 项');
    expect(toolSummary({ toolName: 'mcp__bossagent__upsert_profile_items', status: 'done', envelope }, t)).toBe('解析简历档案 → 新增 12 项');
    expect(toolSummary({ toolName: 'mcp__bossagent__save_job_assessments', status: 'error', envelope: preview('保存岗位评估 × 3') }, t)).toBe('保存岗位评估 × 3');
    // M2 的旧写法把预览放在 details 里；这种信封不再被识别为预览
    const legacy = { ok: false, code: 'CONFIRMATION_REQUIRED', details: { requiresConfirmation: true, preview: { title: '旧' } } };
    expect(toolSummary({ toolName: 'mcp__bossagent__upsert_profile_items', status: 'error', envelope: legacy }, t)).toBeNull();
  });

  it('summarises upsert results by created + updated', () => {
    const envelope = { ok: true, data: { created: [{ id: 1 }, { id: 2 }], updated: [{ id: 3 }], skipped: [4], rejected: [], counts: {} } };
    expect(toolSummary({ toolName: 'mcp__bossagent__upsert_profile_items', status: 'done', envelope }, t)).toBe('tool.summary.upsertDone {"n":3}');
    expect(toolSummary({ toolName: 'mcp__bossagent__upsert_profile_items', status: 'running', args: { items: [{}, {}] } }, t)).toBeNull();
  });

  it('counts confirmed items and assessments after execution', () => {
    expect(toolSummary({ toolName: 'mcp__bossagent__confirm_profile_items', status: 'done', envelope: { ok: true, data: { confirmed: 2, counts: {} } } }, t)).toBe('tool.summary.confirmDone {"n":2}');
    expect(toolSummary({ toolName: 'mcp__bossagent__save_job_assessments', status: 'running', args: { assessments: [{}, {}, {}] } }, t)).toBe('tool.summary.saveAssessments {"n":3}');
    // 被拒的项不计入写入条数
    expect(toolSummary({ toolName: 'mcp__bossagent__save_job_assessments', status: 'done', envelope: { ok: true, data: { saved: [1], rejected: [{ index: 1 }] } } }, t)).toBe('tool.summary.saveAssessments {"n":1}');
  });

  it('describes read tools by version / count', () => {
    expect(toolSummary({ toolName: 'mcp__bossagent__get_resume', status: 'running', args: { version: 2 } }, t)).toBe('tool.summary.getResumeVersion {"version":2}');
    expect(toolSummary({ toolName: 'mcp__bossagent__get_resume', status: 'done', envelope: { ok: true, data: { resume: { version: 3 }, text: '…' } } }, t)).toBe('tool.summary.getResumeVersion {"version":3}');
    expect(toolSummary({ toolName: 'mcp__bossagent__get_resume', status: 'done', envelope: { ok: true, data: { id: 1, version: 1 } } }, t)).toBe('tool.summary.getResumeVersion {"version":1}');
    expect(toolSummary({ toolName: 'mcp__bossagent__get_resume', status: 'running' }, t)).toBe('tool.summary.getResume');
    expect(toolSummary({ toolName: 'mcp__bossagent__get_profile', status: 'done', envelope: { ok: true, data: { items: [{}, {}], next_cursor: null, counts: {} } } }, t)).toBe('tool.summary.getProfileCount {"n":2}');
    expect(toolSummary({ toolName: 'mcp__bossagent__get_profile', status: 'running' }, t)).toBe('tool.summary.getProfile');
    expect(toolSummary({ toolName: 'mcp__bossagent__list_candidates', status: 'done', envelope: { ok: true, data: { items: [{}], next_cursor: null, total: 1 } } }, t)).toBe('tool.summary.listCandidatesCount {"n":1}');
  });

  it('names the candidate status with the localized label', () => {
    expect(toolSummary({ toolName: 'mcp__bossagent__set_candidate_status', status: 'running', args: { job_id: 5, status: 'shortlisted' } }, t)).toBe('tool.summary.setCandidate {"status":"jobs.candidate.status.shortlisted"}');
    expect(toolSummary({ toolName: 'mcp__bossagent__set_candidate_status', status: 'done', envelope: { ok: true, data: { id: 5, status: 'applied' } } }, t)).toBe('tool.summary.setCandidate {"status":"jobs.candidate.status.applied"}');
    expect(toolSummary({ toolName: 'mcp__bossagent__set_candidate_status', status: 'done' }, t)).toBeNull();
  });

  it('summarises the M3 suggestion / tailored tools', () => {
    expect(toolSummary({ toolName: 'mcp__bossagent__save_resume_suggestions', status: 'error', envelope: preview('保存建议草案 × 6') }, t)).toBe('保存建议草案 × 6');
    expect(toolSummary({ toolName: 'mcp__bossagent__save_resume_suggestions', status: 'running', args: { items: [{}, {}, {}] } }, t)).toBe('tool.summary.saveSuggestions {"n":3}');
    expect(toolSummary({ toolName: 'mcp__bossagent__save_resume_suggestions', status: 'done', envelope: { ok: true, data: { id: 11, job_id: 5, revision: 1, items: [{}, {}] } } }, t)).toBe('tool.summary.saveSuggestions {"n":2}');
    expect(toolSummary({ toolName: 'mcp__bossagent__get_resume_suggestions', status: 'running', args: { job_id: 5 } }, t)).toBe('tool.summary.getSuggestions');
    expect(toolSummary({ toolName: 'mcp__bossagent__get_resume_suggestions', status: 'done', envelope: { ok: true, data: null } }, t)).toBe('tool.summary.getSuggestionsNone');
    expect(toolSummary({ toolName: 'mcp__bossagent__get_resume_suggestions', status: 'done', envelope: { ok: true, data: { id: 11, revision: 2, items: [{}] } } }, t)).toBe('tool.summary.getSuggestionsVersion {"version":2,"n":1}');
    expect(toolSummary({ toolName: 'mcp__bossagent__save_tailored_resume', status: 'running', args: { content_blocks: [{}, {}, {}, {}] } }, t)).toBe('tool.summary.saveTailoredResume {"n":4}');
    expect(toolSummary({ toolName: 'mcp__bossagent__save_tailored_resume', status: 'done', envelope: { ok: true, data: { id: 3, revision: 1, blocks: [{}, {}] } } }, t)).toBe('tool.summary.saveTailoredResume {"n":2}');
    expect(toolSummary({ toolName: 'mcp__bossagent__list_tailored_resumes', status: 'running' }, t)).toBe('tool.summary.listTailoredResumes');
    expect(toolSummary({ toolName: 'mcp__bossagent__list_tailored_resumes', status: 'done', envelope: { ok: true, data: [{ id: 3 }] } }, t)).toBe('tool.summary.listTailoredResumesCount {"n":1}');
    expect(toolSummary({ toolName: 'mcp__bossagent__get_tailored_resume', status: 'done', envelope: { ok: true, data: { id: 3, revision: 4, blocks: [] } } }, t)).toBe('tool.summary.getTailoredResumeVersion {"version":4}');
    expect(toolSummary({ toolName: 'mcp__bossagent__get_tailored_resume', status: 'done', envelope: { ok: true, data: { id: 3, blocks: [] } } }, t)).toBe('tool.summary.getTailoredResume');
  });

  it('summarises the M4 conversation reads and platform writes', () => {
    expect(toolSummary({ toolName: 'mcp__bossagent__get_conversation', status: 'done', envelope: { ok: true, data: null } }, t)).toBe('tool.summary.getConversationNone');
    expect(toolSummary({ toolName: 'mcp__bossagent__get_conversation', status: 'running' }, t)).toBe('tool.summary.getConversation');
    expect(toolSummary({ toolName: 'mcp__bossagent__get_conversation', status: 'done', envelope: { ok: true, data: { id: 1, messages: [{}, {}, {}] } } }, t)).toBe('tool.summary.getConversationCount {"n":3}');
    expect(toolSummary({ toolName: 'mcp__bossagent__list_conversations', status: 'running' }, t)).toBe('tool.summary.listConversations');
    expect(toolSummary({ toolName: 'mcp__bossagent__list_conversations', status: 'done', envelope: { ok: true, data: { items: [{}, {}] } } }, t)).toBe('tool.summary.listConversationsCount {"n":2}');
    expect(toolSummary({ toolName: 'mcp__bossagent__list_interviews', status: 'running' }, t)).toBe('tool.summary.listInterviews');
    expect(toolSummary({ toolName: 'mcp__bossagent__list_interviews', status: 'done', envelope: { ok: true, data: { items: [{}, {}, {}] } } }, t)).toBe('tool.summary.listInterviewsCount {"n":3}');
    expect(toolSummary({ toolName: 'mcp__bossagent__get_interview', status: 'running' }, t)).toBe('tool.summary.getInterview');
    expect(toolSummary({ toolName: 'mcp__bossagent__get_interview', status: 'done', envelope: { ok: true, data: { id: 3, messages: [{}, {}] } } }, t)).toBe('tool.summary.getInterviewCount {"n":2}');

    expect(toolSummary({ toolName: 'mcp__bossagent__send_message', status: 'error', envelope: preview('发消息：字节跳动 · 后端开发') }, t)).toBe('发消息：字节跳动 · 后端开发');
    expect(toolSummary({ toolName: 'mcp__bossagent__send_message', status: 'running', args: { job_id: 10, text: '您好' } }, t)).toBe('tool.summary.writeAction {"action":"write.action.send_message"}');
    expect(toolSummary({ toolName: 'mcp__bossagent__send_message', status: 'done', envelope: { ok: true, data: { status: 'unverified', attempt: null, conversation: null, warnings: [] } } }, t)).toBe('tool.summary.writeDone {"action":"write.action.send_message","status":"write.status.unverified"}');
    expect(toolSummary({ toolName: 'mcp__bossagent__send_greeting', status: 'done', envelope: { ok: true, data: { status: 'already_greeted', attempt: null, conversation: null, warnings: [] } } }, t)).toBe('tool.summary.writeDone {"action":"write.action.send_greeting","status":"write.status.already_greeted"}');
    // 服务端新增的结论状态 → 本地「未知结论」文案（不会误报成已核验）
    expect(toolSummary({ toolName: 'mcp__bossagent__exchange_wechat', status: 'done', envelope: { ok: true, data: { status: 'something-new', attempt: null, conversation: null, warnings: [] } } }, t)).toBe('tool.summary.writeDone {"action":"write.action.exchange_wechat","status":"write.status.unknown"}');
  });

  it('summarizes the M5 interview tools by question target and server-computed score', () => {
    // 预览（is_error）→ 服务端预览标题；执行中只能报方案题量；执行后 data 即 InterviewDetail
    expect(toolSummary({ toolName: 'mcp__bossagent__create_interview', status: 'error', envelope: preview('开始技术面（8 题）') }, t)).toBe('开始技术面（8 题）');
    expect(toolSummary({ toolName: 'mcp__bossagent__create_interview', status: 'running', args: { job_id: 10, question_target: 6 } }, t)).toBe('tool.summary.createInterview {"n":6}');
    expect(toolSummary({ toolName: 'mcp__bossagent__create_interview', status: 'done', envelope: { ok: true, data: { id: 3, question_target: 10 } } }, t)).toBe('tool.summary.createInterview {"n":10}');
    expect(toolSummary({ toolName: 'mcp__bossagent__create_interview', status: 'running', args: { job_id: 10 } }, t)).toBeNull();

    expect(toolSummary({ toolName: 'mcp__bossagent__finish_interview', status: 'error', envelope: preview('提交面试报告 · 总分 73 / 100') }, t)).toBe('提交面试报告 · 总分 73 / 100');
    expect(toolSummary({ toolName: 'mcp__bossagent__finish_interview', status: 'running', args: { interview_id: 3 } }, t)).toBeNull();
    expect(toolSummary({ toolName: 'mcp__bossagent__finish_interview', status: 'done', envelope: { ok: true, data: { id: 3, status: 'completed', total_score: 73 } } }, t)).toBe('tool.summary.finishInterview {"score":73}');
  });

  it('returns nothing for other tools and for failures', () => {
    expect(toolSummary({ toolName: 'mcp__bossagent__search_jobs', status: 'done', envelope: { ok: true, data: { items: [] } } }, t)).toBeNull();
    expect(toolSummary({ toolName: 'mcp__bossagent__get_profile', status: 'error', envelope: { ok: false, message: 'x' } }, t)).toBeNull();
    expect(toolSummary({ toolName: 'read', status: 'running' }, t)).toBeNull();
  });
});
