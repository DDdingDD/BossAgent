// 确认卡片展示模型的测试（M6，PRD F-04-03）。样例的 target / params 键集与 Rust `mcp::preview_contract` 的样例逐个对应：
// 那边出票前核对形状，并在 Rust 测试里核对本文件的 KNOWN_ACTIONS 与它的动作表一致；这边核对「给定形状能整理出什么」。
// 翻译用真实的 zh-CN 语言包，缺键会以键名本身出现在结果里，由「不残留未翻译的键」一条统一断言。

import { describe, expect, it } from 'vitest';
import type { TranslateFn } from '../agent/ready';
import zhCN from '../i18n/locales/zh-CN.json';
import type { Ticket } from '../types';
import { KNOWN_ACTIONS, pendingConfirmationCount, summarizeTicket, ticketPhase } from './confirmationPreview';

type Tree = string | { [key: string]: Tree };

function flatten(tree: Tree, prefix = ''): Record<string, string> {
  if (typeof tree === 'string') return { [prefix]: tree };
  return Object.fromEntries(Object.entries(tree).flatMap(([key, value]) => Object.entries(flatten(value, prefix ? `${prefix}.${key}` : key))));
}

const zh = flatten(zhCN as Tree);

/** 用真实 zh-CN 语言包翻译：缺键返回 defaultValue（没有则返回键名），按 i18next 的插值语法替换。 */
const t: TranslateFn = (key, options = {}) => {
  const template = zh[key];
  if (template === undefined) return 'defaultValue' in options ? String(options.defaultValue) : key;
  return template.replace(/{{\s*(\w+)\s*}}/g, (_match, name: string) => String(options[name] ?? ''));
};

const JOB = { project_id: 1, name: 'go-backend', job_id: 10, title: 'Go 后端', company: '某公司', salary_text: '20-30K' };
const PROJECT = { project_id: 1, name: 'go-backend' };

function ticket(action: string, target: unknown, params: Record<string, unknown>, extra: Record<string, unknown> = {}, overrides: Partial<Ticket> = {}): Ticket {
  return {
    id: 't1',
    action,
    project_id: 1,
    job_id: null,
    origin: 'agent',
    status: 'pending',
    fingerprint: 'fingerprint',
    reject_reason: null,
    expires_at: '2026-12-07T12:10:00Z',
    preview: { action, title: '服务端标题', target, params, impact: '影响', warnings: [], ...extra },
    ...overrides,
  };
}

/** 与 Rust 侧样例同形的 12 张预览（键集一一对应 `backend/src/mcp/preview_contract.rs` 的 `sample`）。 */
const SAMPLES: Record<string, Ticket> = {
  create_project: ticket('create_project', { name: 'go-backend' }, { name: 'go-backend', template: null }),
  update_project_config: ticket(
    'update_project_config',
    PROJECT,
    { keywords: ['Go', 'Rust'], cities: { 上海: 101210100 }, limits: { max_jobs: 50 }, min_salary: 20, blacklist: { companies: ['某外包'] } },
  ),
  request_login: ticket('request_login', PROJECT, {}),
  start_collection: ticket(
    'start_collection',
    PROJECT,
    {
      keywords: ['Go', 'Rust'],
      cities: { 上海: 101210100, 杭州: 101210100 + 1 },
      filters: { position: '', jobType: '', salary: '406', experience: '', degree: '', industry: '', scale: '', stage: '' },
      limits: { new_job_target: 40, max_jobs: 100, max_scrolls: 30 },
      min_salary: null,
      blacklist: { keywords: [], companies: ['某外包'] },
    },
  ),
  set_candidate_status: ticket('set_candidate_status', JOB, { job_id: 10, status: 'shortlisted', note: '约了周三' }, {}, { job_id: 10 }),
  save_job_assessments: ticket(
    'save_job_assessments',
    PROJECT,
    { assessments: [{ job_id: 10, verdict: 'recommend' }, { job_id: 11, verdict: 'skip' }] },
    {
      items: [
        { job_id: 10, title: 'Go 后端', company: '某公司', verdict: '推荐', covered: ['[P-1]', '[P-4]'] },
        { job_id: 11, title: 'Rust 后端', company: '另一家', verdict: '不建议', covered: [] },
      ],
    },
  ),
  upsert_profile_items: ticket(
    'upsert_profile_items',
    { ...PROJECT, resume_id: 3, resume_version: 2, file_name: 'resume.md' },
    {
      resume_id: 3,
      items: [
        { kind: 'skill', label: 'Go', detail: { years: 4 }, source_quote: '熟悉 Go 语言' },
        { kind: 'experience', label: '某公司 · 后端工程师', detail: {}, source_quote: '2022–2026 就职于某公司' },
      ],
    },
  ),
  confirm_profile_items: ticket('confirm_profile_items', PROJECT, { ids: [3, 4] }, { items: [{ ref: '[P-3]', kind: 'skill', label: 'Go' }, { ref: '[P-4]', kind: 'experience', label: '某公司 · 后端工程师' }] }),
  save_resume_suggestions: ticket(
    'save_resume_suggestions',
    JOB,
    { job_id: 10, jd_requirements: { required: [], preferred: [], nice_to_have: [] }, items: [] },
    {
      title: '保存建议草案 × 2',
      items: [
        { ref: 'S1', action: 'rewrite', action_label: '改写', risk: 'safe', risk_label: '有依据', suggestion: '把并发经验写在第一条', jd_quote: '熟悉高并发', profile_refs: ['[P-2]'] },
        { ref: 'S2', action: 'needs_confirmation', action_label: '待确认', risk: 'needs_confirmation', risk_label: '待确认', suggestion: '补充 Kubernetes 经历', jd_quote: '熟悉 Kubernetes', profile_refs: [] },
      ],
    },
    { job_id: 10 },
  ),
  save_tailored_resume: ticket(
    'save_tailored_resume',
    { ...JOB, suggestion_id: 5, suggestion_revision: 1 },
    { job_id: 10, suggestion_id: 5, suggestion_revision: 1, content_blocks: [] },
    {
      title: '生成定制简历',
      items: [{ block_id: 'exp-1', kind: 'experience', source_ref: 'S1', profile_refs: ['[P-4]'], text: '主导订单服务重构…' }],
    },
    { job_id: 10 },
  ),
  create_interview: ticket(
    'create_interview',
    JOB,
    {
      job_id: 10,
      mode: 'technical',
      mode_label: '技术面',
      difficulty: 'auto',
      difficulty_label: '自动',
      question_target: 8,
      based_on_resume: true,
      dimensions: [
        { key: 'go_basics', name: 'Go 基础', weight: 30 },
        { key: 'system', name: '系统设计', weight: 70 },
      ],
    },
    {},
    { job_id: 10 },
  ),
  finish_interview: ticket(
    'finish_interview',
    { ...JOB, interview_id: 4 },
    {
      interview_id: 4,
      total_score: 71,
      asked: 8,
      answered: 7,
      dimensions: [{ key: 'go_basics', name: 'Go 基础', weight: 30, score: 4, comment: '扎实' }],
      reviewed_questions: [1, 2],
      jd_gaps: [{ jd_quote: '熟悉 Kubernetes', status: 'missing', status_label: '未覆盖' }],
      improvements: 2,
      resume_suggestions: 1,
    },
    { title: '提交面试报告 · 总分 71 / 100' },
    { job_id: 10 },
  ),
};

const fieldsOf = (preview: Ticket) => summarizeTicket(preview, t).fields.map((field) => [field.key, field.label, field.value]);
const tagsOf = (preview: Ticket) => summarizeTicket(preview, t).rows.map((row) => row.tags.map((item) => `${item.text}:${item.tone}`));
const NOW = Date.parse('2026-12-07T12:00:00Z');

describe('ticket phase', () => {
  it('derives expiry from expires_at for pending and approved tickets only', () => {
    expect(ticketPhase('pending', 60)).toBe('pending');
    expect(ticketPhase('pending', 1)).toBe('pending');
    expect(ticketPhase('pending', 0)).toBe('expired');
    expect(ticketPhase('approved', 0)).toBe('expired');
    expect(ticketPhase('approved', 30)).toBe('approved');
    // 无法解析的过期时间按未过期处理；终态不受时间影响
    expect(ticketPhase('pending', null)).toBe('pending');
    expect(ticketPhase('rejected', 0)).toBe('rejected');
    expect(ticketPhase('consumed', 0)).toBe('consumed');
    expect(ticketPhase('expired', 30)).toBe('expired');
  });

  it('counts only tickets still waiting for the user', () => {
    const at = (seconds: number) => new Date(NOW + seconds * 1000).toISOString();
    const list = [
      { status: 'pending', expires_at: at(600) },
      { status: 'pending', expires_at: at(0) },
      { status: 'pending', expires_at: 'not-a-date' },
      { status: 'approved', expires_at: at(600) },
      { status: 'rejected', expires_at: at(600) },
      { status: 'consumed', expires_at: at(600) },
      { status: 'expired', expires_at: at(600) },
    ] as const;
    expect(pendingConfirmationCount(list, NOW)).toBe(2);
    expect(pendingConfirmationCount([], NOW)).toBe(0);
  });
});

describe('summarizeTicket', () => {
  it('has a sample for every registered action', () => {
    expect(Object.keys(SAMPLES).sort()).toEqual([...KNOWN_ACTIONS].sort());
  });

  it('create_project: the new direction is the headline, not the current direction', () => {
    const summary = summarizeTicket(SAMPLES.create_project, t);
    expect(summary.known).toBe(true);
    expect(summary.headline).toBe('创建求职方向「go-backend」');
    expect(summary.targets).toEqual([]);
    expect(summary.fields).toEqual([]);
    expect(summary.jobId).toBeNull();
    expect(summary.rest).toEqual({ template: null });
  });

  it('update_project_config / start_collection: config fields are localized, filter codes stay in the raw parameters', () => {
    const update = summarizeTicket(SAMPLES.update_project_config, t);
    expect(update.headline).toBe('更新采集配置');
    expect(update.targets).toEqual([{ label: '方向', value: 'go-backend' }]);
    expect(fieldsOf(SAMPLES.update_project_config)).toEqual([
      ['keywords', '关键词', 'Go、Rust'],
      ['cities', '城市', '上海'],
      ['min_salary', '最低薪资（K/月）', '20'],
      ['limits.max_jobs', '最大岗位数', '50'],
      ['blacklist.companies', '公司名黑名单', '某外包'],
    ]);
    // 没传的字段不出行；全部字段都被字段行消费后没有其余参数
    expect(update.rest).toBeNull();

    const start = summarizeTicket(SAMPLES.start_collection, t);
    expect(start.headline).toBe('启动岗位采集');
    expect(fieldsOf(SAMPLES.start_collection)).toEqual([
      ['keywords', '关键词', 'Go、Rust'],
      ['cities', '城市', '上海、杭州'],
      ['filters', '筛选条件', '1 项'],
      ['min_salary', '最低薪资（K/月）', '不限'],
      ['limits.new_job_target', '每次新增目标', '40'],
      ['limits.max_jobs', '最大岗位数', '100'],
      ['limits.max_scrolls', '最大滚动次数', '30'],
      ['blacklist.keywords', '岗位名关键词黑名单', '无'],
      ['blacklist.companies', '公司名黑名单', '某外包'],
    ]);
    expect(Object.keys(start.rest ?? {})).toEqual(['filters']);
  });

  it('request_login has nothing beyond the direction', () => {
    const summary = summarizeTicket(SAMPLES.request_login, t);
    expect(summary.headline).toBe('登录 BOSS 直聘');
    expect(summary.targets).toEqual([{ label: '方向', value: 'go-backend' }]);
    expect(summary.fields).toEqual([]);
    expect(summary.rest).toBeNull();
  });

  it('set_candidate_status keeps the server title and shows the clickable job', () => {
    const summary = summarizeTicket(SAMPLES.set_candidate_status, t);
    expect(summary.headline).toBe('服务端标题');
    expect(summary.jobId).toBe(10);
    expect(summary.jobLabel).toBe('某公司 · Go 后端 · 20-30K');
    expect(fieldsOf(SAMPLES.set_candidate_status)).toEqual([
      ['status', '状态', '已入围'],
      ['note', '备注', '约了周三'],
    ]);
    expect(summary.rest).toBeNull();
    // 空备注 = 清空；未知状态显示原值
    const clearing = ticket('set_candidate_status', JOB, { job_id: 10, status: 'mystery', note: '' }, {}, { job_id: 10 });
    expect(fieldsOf(clearing)).toEqual([
      ['status', '状态', 'mystery'],
      ['note', '备注', '（清空）'],
    ]);
  });

  it('save_job_assessments lists the accepted rows with verdict and profile refs', () => {
    const summary = summarizeTicket(SAMPLES.save_job_assessments, t);
    expect(summary.headline).toBe('保存 2 条岗位评估');
    expect(summary.rows.map((row) => row.title)).toEqual(['某公司 · Go 后端', '另一家 · Rust 后端']);
    expect(tagsOf(SAMPLES.save_job_assessments)).toEqual([
      ['推荐:ok', '[P-1]:muted', '[P-4]:muted'],
      ['不建议:muted'],
    ]);
    // 条目原始参数仍在「其余参数」里
    expect(Object.keys(summary.rest ?? {})).toEqual(['assessments']);
    // 预览缺 items 时回退数 params 里的条数
    expect(summarizeTicket(ticket('save_job_assessments', PROJECT, { assessments: [{ job_id: 1 }] }), t).headline).toBe('保存 1 条岗位评估');
  });

  it('upsert_profile_items / confirm_profile_items list items with their kind and source', () => {
    const upsert = summarizeTicket(SAMPLES.upsert_profile_items, t);
    expect(upsert.headline).toBe('服务端标题');
    expect(upsert.targets).toEqual([
      { label: '方向', value: 'go-backend' },
      { label: '来源简历', value: 'resume.md · 第 2 版' },
    ]);
    expect(upsert.rows.map((row) => [row.title, row.tags.map((item) => `${item.text}:${item.tone}`), row.note])).toEqual([
      ['Go', ['技能:accent'], '熟悉 Go 语言'],
      ['某公司 · 后端工程师', ['工作经历:accent'], '2022–2026 就职于某公司'],
    ]);
    expect(Object.keys(upsert.rest ?? {})).toEqual(['items']);

    const confirm = summarizeTicket(SAMPLES.confirm_profile_items, t);
    expect(confirm.headline).toBe('确认 2 项档案');
    expect(confirm.rows.map((row) => [row.title, row.note])).toEqual([
      ['Go', '[P-3]'],
      ['某公司 · 后端工程师', '[P-4]'],
    ]);
    expect(confirm.rows.map((row) => row.key)).toEqual(['0:[P-3]', '1:[P-4]']);
    expect(confirm.rest).toBeNull();
  });

  it('save_resume_suggestions: one tag per label, risk decides the tone', () => {
    const summary = summarizeTicket(SAMPLES.save_resume_suggestions, t);
    expect(summary.headline).toBe('保存建议草案 × 2');
    expect(summary.jobId).toBe(10);
    expect(tagsOf(SAMPLES.save_resume_suggestions)).toEqual([
      ['改写:muted', '有依据:ok', '[P-2]:muted'],
      // 动作与风险都是「待确认」：只留一个
      ['待确认:warn'],
    ]);
    expect(summary.rows.map((row) => [row.title, row.note])).toEqual([
      ['把并发经验写在第一条', '熟悉高并发'],
      ['补充 Kubernetes 经历', '熟悉 Kubernetes'],
    ]);
    expect(Object.keys(summary.rest ?? {}).sort()).toEqual(['items', 'jd_requirements']);
  });

  it('save_tailored_resume names the suggestion draft and lists blocks with their sources', () => {
    const summary = summarizeTicket(SAMPLES.save_tailored_resume, t);
    expect(summary.headline).toBe('生成定制简历');
    expect(fieldsOf(SAMPLES.save_tailored_resume)).toEqual([['suggestion', '建议草案', '#5 · 第 1 版']]);
    expect(summary.rows).toHaveLength(1);
    expect(summary.rows[0]?.title).toBe('主导订单服务重构…');
    expect(tagsOf(SAMPLES.save_tailored_resume)).toEqual([['经历:accent', '[P-4]:muted', 'S1:accent']]);
    expect(summary.rows[0]?.note).toBe('exp-1');
    expect(Object.keys(summary.rest ?? {})).toEqual(['content_blocks']);
  });

  it('create_interview summarizes mode, difficulty, size and weighted dimensions', () => {
    const summary = summarizeTicket(SAMPLES.create_interview, t);
    expect(summary.headline).toBe('开始技术面 · 8 题');
    expect(fieldsOf(SAMPLES.create_interview)).toEqual([
      ['mode', '面试模式', '技术面'],
      ['difficulty', '难度', '难度自适应'],
      ['question_target', '题量', '8 题'],
      ['based_on_resume', '基于简历追问', '是'],
    ]);
    expect(summary.rows.map((row) => [row.title, row.tags.map((item) => `${item.text}:${item.tone}`)])).toEqual([
      ['Go 基础', ['30%:muted']],
      ['系统设计', ['70%:muted']],
    ]);
    expect(summary.rest).toBeNull();
  });

  it('finish_interview shows the server-computed score and per-dimension scores', () => {
    const summary = summarizeTicket(SAMPLES.finish_interview, t);
    expect(summary.headline).toBe('提交面试报告 · 总分 71 / 100');
    expect(fieldsOf(SAMPLES.finish_interview)).toEqual([
      ['total_score', '总分', '71 / 100'],
      ['answered', '已答 / 已问', '7 / 8'],
      ['reviewed_questions', '逐题点评', '2 条'],
      ['jd_gaps', 'JD 对照', '1 条'],
      ['improvements', '改进建议', '2 条'],
      ['resume_suggestions', '简历建议', '1 条'],
    ]);
    expect(summary.rows.map((row) => [row.title, row.note])).toEqual([['Go 基础', '扎实']]);
    expect(tagsOf(SAMPLES.finish_interview)).toEqual([['4 / 5:accent', '30%:muted']]);
    expect(summary.rest).toBeNull();
  });

  it('falls back to the raw target / params for an unregistered action', () => {
    const preview = ticket('do_something', { name: 'go-backend' }, { job_id: 10, items: [{ ref: 'X1', kind: 'skill', label: 'Go' }] }, { items: [{ label: 'Go', covered: ['[P-1]'] }, 'junk'] });
    const summary = summarizeTicket(preview, t);
    expect(summary.known).toBe(false);
    expect(summary.headline).toBe('服务端标题');
    expect(summary.rows.map((row) => [row.title, row.tags.map((item) => `${item.text}:${item.tone}`)])).toEqual([['Go', ['[P-1]:muted']], ['#1', []]]);
    expect(summary.rest).toEqual({ target: { name: 'go-backend' }, job_id: 10, items: [{ ref: 'X1', kind: 'skill', label: 'Go' }] });
  });

  it('tolerates malformed previews without throwing', () => {
    const broken = ticket('create_interview', null, 'oops' as unknown as Record<string, unknown>, { title: '' });
    const summary = summarizeTicket(broken, t);
    expect(summary.headline).toBe('create_interview');
    expect(summary.targets).toEqual([]);
    expect(summary.fields).toEqual([]);
    expect(summary.rows).toEqual([]);
    expect(summary.rest).toBeNull();
  });

  it('leaves no unresolved i18n key in any known-action summary', () => {
    for (const [action, preview] of Object.entries(SAMPLES)) {
      const summary = summarizeTicket(preview, t);
      const texts = [summary.headline, summary.jobLabel, ...summary.targets.flatMap((line) => [line.label, line.value]), ...summary.fields.flatMap((field) => [field.label, field.value]), ...summary.rows.flatMap((row) => [row.title, row.note ?? '', ...row.tags.map((item) => item.text)])];
      for (const text of texts) expect(text, `${action}: ${text}`).not.toMatch(/^[a-z][\w]*(\.[\w]+)+$/);
    }
  });
});
