import { describe, expect, it } from 'vitest';
import { dispatchDataEvent, initialState, parseAutoRetry, parseConversationUpdated, parseInterviewSummary, parseJobsUpdated, parseProfileUpdated, reducer, type Action } from './useAgentStream';
import type { ConfirmationResolved, Envelope, InterviewSummary, PiAgentEvent, Ticket } from '../types';

function ticket(id: string, status: Ticket['status'] = 'pending'): Ticket {
  return {
    id,
    action: 'create_project',
    project_id: 1,
    job_id: null,
    origin: 'agent',
    status,
    fingerprint: 'fingerprint',
    reject_reason: null,
    expires_at: '2026-12-03T12:00:00Z',
    preview: {
      action: 'create_project',
      title: 'Create direction',
      target: null,
      params: {},
      impact: '',
      warnings: [],
    },
  };
}

function resolution(id: string, status: ConfirmationResolved['status']): ConfirmationResolved {
  return { id, action: 'create_project', status, result: '', reason: null };
}

describe('confirmation hydration ordering', () => {
  it('keeps a resolution that arrives before an older open-ticket response', () => {
    let state = reducer(initialState, { type: 'confirmationCreated', ticket: ticket('t1') });
    state = reducer(state, { type: 'confirmationResolved', payload: resolution('t1', 'consumed'), seq: 12 });
    state = reducer(state, { type: 'confirmationsHydrated', tickets: [ticket('t1')], knownIds: ['t1'] });

    expect(state.confirmations.t1.status).toBe('consumed');
    expect(state.confirmationResolutions.t1.seq).toBe(12);
  });

  it('does not let a late Created event resurrect a rejected ticket', () => {
    let state = reducer(initialState, {
      type: 'confirmationResolved',
      payload: { ...resolution('t1', 'rejected'), reason: 'user_rejected' },
      seq: 8,
    });
    state = reducer(state, { type: 'confirmationCreated', ticket: ticket('t1') });

    expect(state.confirmations.t1.status).toBe('rejected');
    expect(state.confirmations.t1.reject_reason).toBe('user_rejected');
  });

  it('hydrates the authoritative ticket origin after a renderer refresh', () => {
    const hydrated = { ...ticket('ui-write'), action: 'send_message', job_id: 10, origin: 'ui' };
    const state = reducer(initialState, { type: 'confirmationsHydrated', tickets: [hydrated], knownIds: [] });
    expect(state.confirmations['ui-write'].origin).toBe('ui');
  });

  it('only removes open tickets known when hydration started', () => {
    let state = reducer(initialState, { type: 'confirmationsHydrated', tickets: [ticket('old')], knownIds: [] });
    state = reducer(state, { type: 'confirmationCreated', ticket: ticket('new') });
    state = reducer(state, { type: 'confirmationsHydrated', tickets: [], knownIds: ['old'] });

    expect(state.confirmations.old).toBeUndefined();
    expect(state.confirmations.new.status).toBe('pending');
  });

  it('ignores an older resolution sequence and preserves approved over pending', () => {
    let state = reducer(initialState, { type: 'confirmationCreated', ticket: ticket('t1', 'approved') });
    state = reducer(state, { type: 'confirmationResolved', payload: resolution('t1', 'consumed'), seq: 20 });
    state = reducer(state, { type: 'confirmationResolved', payload: resolution('t1', 'rejected'), seq: 19 });
    state = reducer(state, { type: 'confirmationCreated', ticket: ticket('t1', 'pending') });

    expect(state.confirmations.t1.status).toBe('consumed');
    expect(state.confirmationResolutions.t1.seq).toBe(20);
  });
});

describe('replayed business events', () => {
  function replay(kind: string, seq: number, payload: unknown) {
    const actions: Action[] = [];
    const env: Envelope = { kind, seq, ts: '2026-12-05T12:00:00Z', payload };
    dispatchDataEvent((action) => actions.push(action), env, new Set());
    return actions.reduce(reducer, initialState);
  }

  it('feeds jobs and profile compensation through the live reducers', () => {
    const jobs = replay('jobs.updated', 31, { reason: 'assessment', inserted: 0, updated: 2, rejected: 1 });
    expect(jobs.jobsUpdated).toEqual({ seq: 31, reason: 'assessment', inserted: 0, updated: 2, rejected: 1 });
    expect(jobs.lastSeq).toBe(31);

    const profile = replay('profile.updated', 32, { reason: 'confirm', counts: { pending: 1, confirmed: 4, rejected: 0 } });
    expect(profile.profileUpdated).toEqual({ seq: 32, reason: 'confirm', counts: { pending: 1, confirmed: 4, rejected: 0 } });
    expect(profile.lastSeq).toBe(32);
  });

  it('ignores duplicate or late business event sequences', () => {
    let state = reducer(initialState, { type: 'jobsUpdated', payload: { reason: 'assessment', updated: 2 }, seq: 31 });
    state = reducer(state, { type: 'jobsUpdated', payload: { reason: 'candidate', updated: 1 }, seq: 30 });
    state = reducer(state, { type: 'profileUpdated', payload: { reason: 'confirm' }, seq: 32 });
    state = reducer(state, { type: 'profileUpdated', payload: { reason: 'reject' }, seq: 32 });

    expect(state.jobsUpdated?.reason).toBe('assessment');
    expect(state.jobsUpdated?.seq).toBe(31);
    expect(state.profileUpdated?.reason).toBe('confirm');
  });

  it('requests authoritative reloads when replay is incomplete and resets on project switch', () => {
    let state = reducer(initialState, { type: 'dataReload' });
    state = reducer(state, { type: 'dataReload' });
    expect(state.dataRevision).toBe(2);
    expect(reducer(state, { type: 'reset' }).dataRevision).toBe(0);
  });
});

describe('jobs.updated tracking', () => {
  it('keeps only the latest ingest summary and clears it on project switch', () => {
    let state = reducer(initialState, { type: 'jobsUpdated', payload: { reason: 'collection', inserted: 3, updated: 1, rejected: 0 }, seq: 5 });
    expect(state.jobsUpdated).toEqual({ seq: 5, reason: 'collection', inserted: 3, updated: 1, rejected: 0 });

    state = reducer(state, { type: 'jobsUpdated', payload: { reason: 'collection', inserted: 0, updated: 2, rejected: 1 }, seq: 6 });
    expect(state.jobsUpdated).toEqual({ seq: 6, reason: 'collection', inserted: 0, updated: 2, rejected: 1 });

    state = reducer(state, { type: 'reset' });
    expect(state.jobsUpdated).toBeNull();
  });

  it('tolerates unknown payloads', () => {
    expect(parseJobsUpdated(undefined, 1)).toEqual({ seq: 1, reason: '', inserted: 0, updated: 0, rejected: 0 });
    expect(parseJobsUpdated({ inserted: 'x', updated: 2 }, 3)).toEqual({ seq: 3, reason: '', inserted: 0, updated: 2, rejected: 0 });
  });

  it('carries the rescore reason emitted after profile confirmation', () => {
    const state = reducer(initialState, { type: 'jobsUpdated', payload: { reason: 'rescore', inserted: 0, updated: 12, rejected: 0 }, seq: 9 });
    expect(state.jobsUpdated).toEqual({ seq: 9, reason: 'rescore', inserted: 0, updated: 12, rejected: 0 });
  });
});

describe('profile.updated tracking', () => {
  it('keeps only the latest change and clears it on project switch', () => {
    let state = reducer(initialState, {
      type: 'profileUpdated',
      payload: { reason: 'confirm', counts: { pending: 2, confirmed: 5, rejected: 1 } },
      seq: 21,
    });
    expect(state.profileUpdated).toEqual({ seq: 21, reason: 'confirm', counts: { pending: 2, confirmed: 5, rejected: 1 } });

    state = reducer(state, { type: 'profileUpdated', payload: { reason: 'merge', counts: { pending: 1, confirmed: 5, rejected: 1 } }, seq: 22 });
    expect(state.profileUpdated).toEqual({ seq: 22, reason: 'merge', counts: { pending: 1, confirmed: 5, rejected: 1 } });

    state = reducer(state, { type: 'reset' });
    expect(state.profileUpdated).toBeNull();
  });

  it('tolerates unknown payloads and malformed counts', () => {
    expect(parseProfileUpdated(undefined, 1)).toEqual({ seq: 1, reason: '', counts: null });
    expect(parseProfileUpdated({ reason: 'create', counts: 'x' }, 2)).toEqual({ seq: 2, reason: 'create', counts: null });
    expect(parseProfileUpdated({ reason: 'split', counts: { pending: 3 } }, 3)).toEqual({ seq: 3, reason: 'split', counts: { pending: 3, confirmed: 0, rejected: 0 } });
  });
});

describe('conversation.update tracking (M4)', () => {
  it('records the latest seq per job and clears on project switch', () => {
    let state = reducer(initialState, { type: 'conversationUpdated', jobId: 10, seq: 41 });
    state = reducer(state, { type: 'conversationUpdated', jobId: 11, seq: 42 });
    // 全量同步会连续发出多条：后到的岗位不会让先到的岗位丢失自己的水位
    state = reducer(state, { type: 'conversationUpdated', jobId: 10, seq: 40 });
    expect(state.conversationUpdated).toEqual({ 10: 41, 11: 42 });
    state = reducer(state, { type: 'conversationUpdated', jobId: 10, seq: 43 });
    expect(state.conversationUpdated[10]).toBe(43);
    expect(reducer(state, { type: 'reset' }).conversationUpdated).toEqual({});
  });

  it('tolerates unknown payloads and drops events without a usable job id', () => {
    expect(parseConversationUpdated(undefined)).toEqual({ jobId: 0, conversationId: null });
    expect(parseConversationUpdated({ conversation_id: 5, job_id: 'x' })).toEqual({ jobId: 0, conversationId: 5 });
    const actions: Action[] = [];
    dispatchDataEvent((action) => actions.push(action), { kind: 'conversation.update', seq: 50, ts: 't', payload: { conversation_id: 5, job_id: 10 } }, new Set());
    expect(actions).toEqual([{ type: 'seq', seq: 50 }, { type: 'conversationUpdated', jobId: 10, seq: 50 }]);
    const dropped: Action[] = [];
    dispatchDataEvent((action) => dropped.push(action), { kind: 'conversation.update', seq: 51, ts: 't', payload: { conversation_id: 5, job_id: null } }, new Set());
    expect(dropped).toEqual([{ type: 'seq', seq: 51 }]);
  });
});

describe('interview.update tracking (M5)', () => {
  const summary = (id: number, status: string, asked: number): InterviewSummary => ({
    id,
    project_id: 1,
    job_id: 10,
    job: { id: 10, title: '后端', company: '某公司', city: '上海', salary_text: '20K' },
    mode: 'technical',
    difficulty: 'auto',
    question_target: 8,
    status,
    pi_session_id: 's1',
    asked,
    answered: 0,
    hint_count: 0,
    skip_count: 0,
    total_score: null,
    started_at: '2026-12-06T10:00:00Z',
    ended_at: null,
  });

  it('keeps the newest summary per interview and clears on project switch', () => {
    let state = reducer(initialState, { type: 'interviewUpdated', summary: summary(3, 'active', 1), seq: 10 });
    state = reducer(state, { type: 'interviewUpdated', summary: summary(3, 'completed', 8), seq: 12 });
    // 问答每落库一次就发一条：迟到的旧事件不能把摘要回滚
    state = reducer(state, { type: 'interviewUpdated', summary: summary(3, 'active', 2), seq: 11 });
    state = reducer(state, { type: 'interviewUpdated', summary: summary(4, 'active', 1), seq: 13 });
    expect(state.interview[3]).toEqual({ seq: 12, summary: summary(3, 'completed', 8) });
    expect(state.interview[4]?.seq).toBe(13);
    expect(reducer(state, { type: 'reset' }).interview).toEqual({});
  });

  it('keeps a dismissal across unrelated events and clears it on project switch', () => {
    let state = reducer(initialState, { type: 'interviewDismissed', id: 3 });
    state = reducer(state, { type: 'jobsUpdated', payload: { reason: 'collection', inserted: 1 }, seq: 14 });
    state = reducer(state, { type: 'profileUpdated', payload: { reason: 'confirm' }, seq: 15 });
    expect(state.dismissedInterviewId).toBe(3);
    expect(reducer(state, { type: 'reset' }).dismissedInterviewId).toBeNull();
  });

  it('does not dismiss a new interview with a different id', () => {
    let state = reducer(initialState, { type: 'interviewDismissed', id: 3 });
    state = reducer(state, { type: 'interviewUpdated', summary: summary(4, 'active', 1), seq: 16 });
    expect(state.dismissedInterviewId).toBe(3);
    expect(state.interview[4]?.summary.id).not.toBe(state.dismissedInterviewId);
  });

  it('tolerates partial payloads and drops events without a usable summary', () => {
    expect(parseInterviewSummary(undefined)).toBeNull();
    expect(parseInterviewSummary({ id: 0, job_id: 10, status: 'active', pi_session_id: 's1' })).toBeNull();
    expect(parseInterviewSummary({ id: 3, status: 'active', pi_session_id: 's1' })).toBeNull();
    expect(parseInterviewSummary({ id: 3, job_id: 10, status: 'active' })).toBeNull();
    const parsed = parseInterviewSummary({ id: 3, job_id: 10, status: 'active', pi_session_id: 's1', mode: 'technical', total_score: 71 });
    expect(parsed).toEqual({
      id: 3,
      project_id: 0,
      job_id: 10,
      job: { id: 10, title: '', company: '', city: '', salary_text: '' },
      mode: 'technical',
      difficulty: null,
      question_target: null,
      status: 'active',
      pi_session_id: 's1',
      asked: 0,
      answered: 0,
      hint_count: 0,
      skip_count: 0,
      total_score: 71,
      started_at: '',
      ended_at: null,
    });

    const actions: Action[] = [];
    dispatchDataEvent((action) => actions.push(action), { kind: 'interview.update', seq: 60, ts: 't', payload: { id: 3, job_id: 10, status: 'active', pi_session_id: 's1' } }, new Set());
    expect(actions.map((action) => action.type)).toEqual(['seq', 'interviewUpdated']);
    const dropped: Action[] = [];
    dispatchDataEvent((action) => dropped.push(action), { kind: 'interview.update', seq: 61, ts: 't', payload: { id: 3, job_id: 10, status: 'active' } }, new Set());
    expect(dropped).toEqual([{ type: 'seq', seq: 61 }]);
  });
});

describe('auto retry tracking (M6)', () => {
  const failedEnd = (errorMessage: string): Action => ({
    type: 'agentEvent',
    event: { type: 'message_end', message: { role: 'assistant', content: '', stopReason: 'error', errorMessage } },
  });
  const start = (attempt: number): Action => ({
    type: 'agentEvent',
    event: { type: 'auto_retry_start', attempt, maxAttempts: 3, delayMs: 2000, errorMessage: 'fetch failed' },
  });

  it('tracks the retry in progress and keeps the failed messages in the raw list', () => {
    let state = reducer(initialState, failedEnd('fetch failed'));
    state = reducer(state, { type: 'agentEvent', event: { type: 'agent_end', willRetry: true } });
    expect(state.retry).toBeNull();
    state = reducer(state, start(1));
    expect(state.retry).toEqual({ attempt: 1, maxAttempts: 3, errorMessage: 'fetch failed' });
    state = reducer(state, failedEnd('503 Service Unavailable'));
    state = reducer(state, start(2));
    expect(state.retry?.attempt).toBe(2);
    // messages 始终是原始列表：折叠只在渲染时做
    expect(state.messages).toHaveLength(2);
    state = reducer(state, { type: 'agentEvent', event: { type: 'auto_retry_end', success: false, attempt: 2, finalError: '503' } });
    expect(state.retry).toBeNull();
    expect(state.messages).toHaveLength(2);
  });

  it('clears a stale retry when the agent settles or a snapshot says it is no longer streaming', () => {
    const state = reducer(initialState, start(1));
    expect(reducer(state, { type: 'agentEvent', event: { type: 'agent_settled' } }).retry).toBeNull();
    expect(reducer(state, { type: 'snapshot', payload: { status: 'ready', is_streaming: false } }).retry).toBeNull();
    expect(reducer(state, { type: 'snapshot', payload: { status: 'streaming', is_streaming: true } }).retry?.attempt).toBe(1);
    expect(reducer(state, { type: 'reset' }).retry).toBeNull();
  });

  it('tolerates partial payloads', () => {
    expect(parseAutoRetry({ type: 'agent_end', willRetry: true })).toBeNull();
    expect(parseAutoRetry({ type: 'auto_retry_start', attempt: 1, maxAttempts: 0, delayMs: 0, errorMessage: 'x' })).toEqual({
      attempt: 1,
      maxAttempts: 0,
      errorMessage: 'x',
    });
    expect(parseAutoRetry({ type: 'auto_retry_start' } as unknown as PiAgentEvent)).toEqual({ attempt: 0, maxAttempts: 0, errorMessage: '' });
  });
});
