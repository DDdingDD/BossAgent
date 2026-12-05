import { describe, expect, it } from 'vitest';
import { ApiError } from '../api';
import type { ToolRun } from '../hooks/useAgentStream';
import type { SuggestionItem, SuggestionView } from '../types';
import {
  approveBlocker,
  conversationSourceOf,
  conversationSourceRef,
  decisionInput,
  decisionsToSave,
  editChange,
  effectiveDecision,
  effectiveText,
  errorItemId,
  factPreset,
  isEdited,
  isRevisionConflict,
  itemRef,
  normalizeText,
  riskTone,
  savedSuggestionFromRun,
  showsEdited,
  tailorResumePrompt,
  toolCallIdForSuggestion,
} from './suggestions';

function item(overrides: Partial<SuggestionItem> = {}): SuggestionItem {
  return {
    suggestion_item_id: 3,
    ref: 'S3',
    action: 'add',
    original: '',
    suggestion: '有 Kafka 实战经验',
    jd_quote: '熟悉消息队列',
    profile_item_ids: [7],
    profile_refs: ['[P-7]'],
    risk: 'safe',
    decision: 'pending',
    edited_text: null,
    effective_text: '有 Kafka 实战经验',
    approvable: true,
    ...overrides,
  };
}

function view(items: SuggestionItem[]): SuggestionView {
  return {
    id: 11,
    project_id: 1,
    job_id: 5,
    job: { id: 5, title: '后端', company: '某公司', city: '上海', salary_text: '20-30K' },
    jd_requirements: { required: [], preferred: [], nice_to_have: [] },
    revision: 2,
    status: 'draft',
    items,
    counts: { total: items.length, approved: 0, rejected: 0, pending: items.length, safe: items.length, needs_confirmation: 0, avoid: 0 },
    created_at: '',
    updated_at: '',
  };
}

describe('normalizeText / itemRef / riskTone', () => {
  it('normalises line endings like the server', () => {
    expect(normalizeText('  a\r\nb\rc  ')).toBe('a\nb\nc');
    expect(itemRef(item())).toBe('S3');
    expect(itemRef({ ref: '', suggestion_item_id: 12 })).toBe('S12');
  });

  it('maps risk to a tone, treating unknown values as needs_confirmation', () => {
    expect(riskTone('safe')).toBe('ok');
    expect(riskTone('needs_confirmation')).toBe('warn');
    expect(riskTone('avoid')).toBe('bad');
    expect(riskTone('something-else')).toBe('warn');
  });
});

describe('approveBlocker', () => {
  it('accepts a safe, bound, unchanged item and leaves approved ones alone', () => {
    expect(approveBlocker(item())).toBeNull();
    expect(approveBlocker(item({ decision: 'approved', approvable: false }))).toBeNull();
    expect(approveBlocker(item(), { decision: 'approved' })).toBeNull();
  });

  it('explains why an item cannot be accepted yet', () => {
    expect(approveBlocker(item({ risk: 'avoid' }))).toBe('avoid');
    expect(approveBlocker(item({ risk: 'needs_confirmation', profile_item_ids: [], profile_refs: [], approvable: false }))).toBe('no_binding');
    expect(approveBlocker(item({ risk: 'needs_confirmation', approvable: false }))).toBe('not_safe');
    // 服务端：编辑后评估过期
    expect(approveBlocker(item({ edited_text: '改过的文本', effective_text: '改过的文本', approvable: false }))).toBe('text_changed');
    // 本地：编辑了还没保存
    expect(approveBlocker(item(), { edited_text: '改过的文本' })).toBe('text_changed');
    expect(approveBlocker(item(), { decision: 'approved', edited_text: '改过的文本' })).toBe('text_changed');
  });
});

describe('local edits', () => {
  it('touches text → decision falls back to pending, rejected stays rejected', () => {
    const approved = item({ decision: 'approved' });
    const edited = editChange(approved, undefined, '有 Kafka / Pulsar 实战经验');
    expect(edited).toEqual({ edited_text: '有 Kafka / Pulsar 实战经验' });
    expect(effectiveDecision(approved, edited)).toBe('pending');
    expect(effectiveText(approved, edited)).toBe('有 Kafka / Pulsar 实战经验');
    expect(showsEdited(approved, edited)).toBe(true);
    expect(showsEdited(approved)).toBe(false);

    const rejected = editChange(item({ decision: 'rejected' }), undefined, 'x');
    expect(effectiveDecision(item({ decision: 'rejected' }), rejected)).toBe('rejected');
  });

  it('reverting to the server text withdraws the edit but keeps an explicit decision', () => {
    const approved = item({ decision: 'approved' });
    expect(editChange(approved, { edited_text: '改' }, approved.effective_text)).toBeUndefined();
    expect(editChange(approved, { decision: 'rejected', edited_text: '改' }, approved.effective_text)).toEqual({ decision: 'rejected' });
    // 与生效文本只差换行 / 首尾空白也算未改动
    expect(editChange(approved, undefined, `  ${approved.effective_text}\r\n`)).toBeUndefined();
  });

  it('keeps the server edit visible and builds PUT inputs that never drop a saved edit', () => {
    const saved = item({ edited_text: '保存过的编辑', effective_text: '保存过的编辑' });
    expect(isEdited(saved)).toBe(true);
    expect(isEdited(item())).toBe(false);
    // 只改决定：带上已保存的编辑（省略会清除它）
    expect(decisionInput(saved, { decision: 'approved' })).toEqual({ item_id: 3, decision: 'approved', edited_text: '保存过的编辑' });
    // 改回 Agent 原文：带原文作为 edited_text
    expect(decisionInput(saved, editChange(saved, undefined, saved.suggestion))).toEqual({ item_id: 3, decision: 'pending', edited_text: '有 Kafka 实战经验' });
  });

  it('produces no input when nothing changed', () => {
    expect(decisionInput(item(), undefined)).toBeNull();
    expect(decisionInput(item(), { decision: 'pending' })).toBeNull();
    const unchanged = editChange(item(), undefined, item().suggestion);
    expect(unchanged).toBeUndefined();
  });

  it('collects the changed items only and rejects an empty batch', () => {
    const items = [item({ suggestion_item_id: 1, ref: 'S1' }), item({ suggestion_item_id: 2, ref: 'S2', decision: 'approved' })];
    const changes = { 1: { decision: 'rejected' as const }, 2: { decision: 'pending' as const } };
    expect(decisionsToSave(view(items), changes)).toEqual([
      { item_id: 1, decision: 'rejected' },
      { item_id: 2, decision: 'pending' },
    ]);
    expect(decisionsToSave(view(items), {})).toBeNull();
    expect(decisionsToSave(view(items), { 1: { decision: 'pending' } })).toBeNull();
  });

  it('normalises edited text before sending', () => {
    const changed = editChange(item(), undefined, '  新文本\r\n');
    expect(decisionInput(item(), changed)).toEqual({ item_id: 3, decision: 'pending', edited_text: '新文本' });
  });
});

describe('tool runs', () => {
  const run = (toolName: string, envelope?: ToolRun['envelope'], status: ToolRun['status'] = 'done'): ToolRun => ({ toolCallId: 'ignored', toolName, status, envelope });

  it('reads the saved suggestion id / job id from a successful save only', () => {
    const ok = { ok: true, data: { id: 11, job_id: 5, job: { id: 5, title: '后端', company: '某公司', city: '上海', salary_text: '' }, items: [] } };
    expect(savedSuggestionFromRun(run('mcp__bossagent__save_resume_suggestions', ok))).toEqual({ suggestionId: 11, jobId: 5, job: { title: '后端', company: '某公司' } });
    // 岗位卡片缺失不影响识别
    expect(savedSuggestionFromRun(run('mcp__bossagent__save_resume_suggestions', { ok: true, data: { id: 11, job_id: 5 } }))).toEqual({ suggestionId: 11, jobId: 5, job: null });
    // 预览（CONFIRMATION_REQUIRED）、失败、执行中、其他工具都不算
    expect(savedSuggestionFromRun(run('mcp__bossagent__save_resume_suggestions', { ok: false, code: 'CONFIRMATION_REQUIRED', requiresConfirmation: true }))).toBeNull();
    expect(savedSuggestionFromRun(run('mcp__bossagent__save_resume_suggestions', { ok: false, code: 'VALIDATION', message: 'x' }))).toBeNull();
    expect(savedSuggestionFromRun(run('mcp__bossagent__save_resume_suggestions', undefined, 'running'))).toBeNull();
    expect(savedSuggestionFromRun(run('mcp__bossagent__save_tailored_resume', { ok: true, data: { id: 11, job_id: 5 } }))).toBeNull();
    expect(savedSuggestionFromRun(undefined)).toBeNull();
  });

  it('finds the last tool call that saved this suggestion', () => {
    const saved = (id: number, status: ToolRun['status'] = 'done'): ToolRun => ({ toolCallId: 'x', toolName: 'mcp__bossagent__save_resume_suggestions', status, envelope: { ok: true, data: { id, job_id: 5 } } });
    const runs: Record<string, ToolRun> = {
      'call-1': { toolCallId: 'call-1', toolName: 'mcp__bossagent__get_profile', status: 'done', envelope: { ok: true, data: {} } },
      'call-2': saved(11),
      'call-3': saved(12),
      'call-4': saved(11, 'running'),
      'call-5': saved(11),
    };
    expect(toolCallIdForSuggestion(runs, 11)).toBe('call-5');
    expect(toolCallIdForSuggestion(runs, 12)).toBe('call-3');
    expect(toolCallIdForSuggestion(runs, 99)).toBeNull();
  });
});

describe('conversation source / errors', () => {
  it('builds a conversation source_ref only with both ids', () => {
    expect(conversationSourceRef('session-1', 'call-5', { suggestion_id: 11, item_id: 3 })).toEqual({
      pi_session_id: 'session-1',
      message_id: 'call-5',
      suggestion_id: 11,
      item_id: 3,
    });
    expect(conversationSourceRef('session-1', 'call-5')).toEqual({ pi_session_id: 'session-1', message_id: 'call-5' });
    expect(conversationSourceRef(null, 'call-5')).toBeNull();
    expect(conversationSourceRef('session-1', null)).toBeNull();
  });

  it('locates the source message of a conversation-sourced profile item', () => {
    const ref = { pi_session_id: 'session-1', message_id: 'call-5' };
    expect(conversationSourceOf({ source: 'conversation', source_ref: ref })).toEqual({ sessionId: 'session-1', toolCallId: 'call-5' });
    expect(conversationSourceOf({ source: 'resume', source_ref: ref })).toBeNull();
    expect(conversationSourceOf({ source: 'conversation', source_ref: { pi_session_id: 'session-1' } })).toBeNull();
    expect(conversationSourceOf({ source: 'conversation', source_ref: { pi_session_id: ' ', message_id: 'call-5' } })).toBeNull();
    expect(conversationSourceOf({ source: 'conversation', source_ref: null })).toBeNull();
  });

  it('recognises revision conflicts and the item a rejection points at', () => {
    const conflict = new ApiError(409, 'REV_CONFLICT', '建议已是第 3 版', { expected_revision: 2, current_revision: 3 });
    const stale = new ApiError(422, 'EVIDENCE_STALE', 'S3 的文本在评估后被修改', { item_id: 3, reason: 'text_changed' });
    expect(isRevisionConflict(conflict)).toBe(true);
    expect(isRevisionConflict(new ApiError(409, 'TASK_RUNNING', 'busy'))).toBe(false);
    expect(isRevisionConflict(new Error('x'))).toBe(false);
    expect(errorItemId(stale)).toBe(3);
    expect(errorItemId(conflict)).toBeNull();
    expect(errorItemId(new ApiError(400, 'VALIDATION', 'x', null))).toBeNull();
    expect(errorItemId('nope')).toBeNull();
  });

  it('asks the Agent to generate the tailored resume for the reviewed job', () => {
    expect(tailorResumePrompt(5)).toBe('/skill:tailor-resume 审阅已完成，请为岗位 #5 生成定制简历');
  });

  it('prefills a confirmed-fact item from the suggestion', () => {
    const preset = factPreset(item({ jd_quote: '熟悉 消息队列\n与 高并发', effective_text: '编辑后的文本', edited_text: '编辑后的文本' }), { pi_session_id: 's', message_id: 'm' });
    expect(preset).toEqual({ kind: 'achievement', label: '熟悉 消息队列 与 高并发', detail: { text: '编辑后的文本' }, source_ref: { pi_session_id: 's', message_id: 'm' } });
    // 没有 JD 原文时用建议文本；过长标题截到 200 字
    expect(factPreset(item({ jd_quote: '' }), {}).label).toBe('有 Kafka 实战经验');
    expect([...factPreset(item({ jd_quote: '长'.repeat(500) }), {}).label]).toHaveLength(200);
  });
});
