// 面试恢复纯函数的测试（M6，PRD F-08-07 / AC-08-6）：水合结果叠加其后的 `interview.update`、找出绑定在别的 Pi 会话上的那场、
// 在会话索引里找到它绑定的会话。

import { describe, expect, it } from 'vitest';
import type { InterviewUpdated } from '../hooks/useAgentStream';
import type { AgentSessionItem, InterviewSummary } from '../types';
import { applyInterviewEvents, resumeDisabledReason, sessionForInterview, staleInterview } from './resume';

function summary(id: number, sessionId: string, startedAt: string, overrides: Partial<InterviewSummary> = {}): InterviewSummary {
  return {
    id,
    project_id: 1,
    job_id: 10,
    job: { id: 10, title: '后端', company: '某公司', city: '上海', salary_text: '20-30K' },
    mode: 'technical',
    difficulty: 'auto',
    question_target: 8,
    status: 'active',
    pi_session_id: sessionId,
    asked: 2,
    answered: 1,
    hint_count: 0,
    skip_count: 0,
    total_score: null,
    started_at: startedAt,
    ended_at: null,
    ...overrides,
  };
}

function event(item: InterviewSummary, seq: number): InterviewUpdated {
  return { seq, summary: item };
}

function session(id: number, sessionId: string): AgentSessionItem {
  return { id, project_id: 1, pi_session_id: sessionId, title: null, created_at: '2026-12-06T09:00:00Z', last_active_at: '2026-12-06T10:00:00Z', is_current: false };
}

const FIRST = summary(1, 's-a', '2026-12-06T10:00:00Z');
const SECOND = summary(2, 's-b', '2026-12-06T11:00:00Z');
const ids = (items: InterviewSummary[]) => items.map((item) => item.id).sort((a, b) => a - b);

describe('applyInterviewEvents', () => {
  it('keeps the hydrated interviews when nothing newer arrived', () => {
    expect(applyInterviewEvents([FIRST, SECOND], {}, 100, 1)).toEqual([FIRST, SECOND]);
    // 不晚于水合的事件已经反映在水合结果里（例如这场早已被后续变化覆盖），不再叠加
    const older = { 1: event(summary(1, 's-a', FIRST.started_at, { status: 'aborted' }), 100) };
    expect(ids(applyInterviewEvents([FIRST, SECOND], older, 100, 1))).toEqual([1, 2]);
  });

  it('lets newer events override, drop and add interviews', () => {
    const events = {
      1: event(summary(1, 's-a', FIRST.started_at, { status: 'aborted', ended_at: '2026-12-06T10:30:00Z' }), 101),
      2: event(summary(2, 's-b', SECOND.started_at, { asked: 5, answered: 4 }), 102),
      3: event(summary(3, 's-c', '2026-12-06T12:00:00Z'), 103),
    };
    const active = applyInterviewEvents([FIRST, SECOND], events, 100, 1);
    expect(ids(active)).toEqual([2, 3]);
    expect(active.find((item) => item.id === 2)?.asked).toBe(5);
    // 水合之后结束的那场不再出现在进行中列表里
    const completed = { 2: event(summary(2, 's-b', SECOND.started_at, { status: 'completed', total_score: 80 }), 104) };
    expect(ids(applyInterviewEvents([FIRST, SECOND], { ...events, ...completed }, 100, 1))).toEqual([3]);
  });

  it('ignores events of another project and hydration items that are not active', () => {
    const other = { 9: event(summary(9, 's-x', '2026-12-06T12:00:00Z', { project_id: 2 }), 101) };
    expect(applyInterviewEvents([FIRST], other, 100, 1)).toEqual([FIRST]);
    expect(applyInterviewEvents([summary(4, 's-a', FIRST.started_at, { status: 'completed' })], {}, 100, 1)).toEqual([]);
  });
});

describe('staleInterview', () => {
  it('returns null without a current Pi session or without another session interviewing', () => {
    expect(staleInterview([FIRST], null)).toBeNull();
    expect(staleInterview([FIRST], 's-a')).toBeNull();
    expect(staleInterview([], 's-b')).toBeNull();
  });

  it('returns the interview bound to another session and follows the session switch', () => {
    const active = [FIRST, SECOND];
    expect(staleInterview(active, 's-b')?.id).toBe(1);
    // 切回面试 1 的会话后，绑定在 s-b 上的那场成了「在别的会话里」的那场
    expect(staleInterview(active, 's-a')?.id).toBe(2);
  });

  it('picks the most recently started one when several sessions each have an interview', () => {
    expect(staleInterview([FIRST, SECOND, summary(3, 's-c', '2026-12-05T08:00:00Z')], 's-d')?.id).toBe(2);
    // 开始时间相同 → id 大的那场
    expect(staleInterview([summary(5, 's-e', SECOND.started_at), summary(6, 's-f', SECOND.started_at)], 's-d')?.id).toBe(6);
  });

  it('composes with the events: abandoning the stale interview reveals the next one', () => {
    const active = applyInterviewEvents([FIRST, SECOND], { 1: event(summary(1, 's-a', FIRST.started_at, { status: 'aborted' }), 101) }, 100, 1);
    expect(staleInterview(active, 's-c')?.id).toBe(2);
  });
});

describe('sessionForInterview', () => {
  it('finds the index row of the bound Pi session', () => {
    const rows = [session(11, 's-a'), session(12, 's-b')];
    expect(sessionForInterview(rows, SECOND)?.id).toBe(12);
    // 会话文件已删 / Pi 未能续上：索引里没有，只能放弃
    expect(sessionForInterview(rows, summary(3, 's-gone', FIRST.started_at))).toBeNull();
    expect(sessionForInterview([], FIRST)).toBeNull();
  });
});

describe('resumeDisabledReason', () => {
  it('blocks while the Agent replies or switches and while Pi is not running', () => {
    expect(resumeDisabledReason('streaming')).toBe('busy');
    expect(resumeDisabledReason('switching')).toBe('busy');
    for (const status of ['idle', 'spawning', 'crashed', 'stopping'] as const) expect(resumeDisabledReason(status), status).toBe('offline');
    expect(resumeDisabledReason(null)).toBe('offline');
    // 回到会话本身不需要模型：没选模型也能切回去
    expect(resumeDisabledReason('ready')).toBeNull();
    expect(resumeDisabledReason('no_model')).toBeNull();
  });
});
