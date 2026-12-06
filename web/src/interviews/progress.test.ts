import { describe, expect, it } from 'vitest';
import type { InterviewUpdated } from '../hooks/useAgentStream';
import type { InterviewSummary, Ticket } from '../types';
import { actionDisabledReason, elapsedSeconds, formatElapsed, interviewSeq, interviewSeqForJob, pendingFinishTicket, targetText } from './progress';

function summary(overrides: Partial<InterviewSummary> = {}): InterviewSummary {
  return {
    id: 7,
    project_id: 1,
    job_id: 10,
    job: { id: 10, title: '后端', company: '某公司', city: '上海', salary_text: '20-30K' },
    mode: 'technical',
    difficulty: 'auto',
    question_target: 8,
    status: 'active',
    pi_session_id: 's1',
    asked: 2,
    answered: 1,
    hint_count: 0,
    skip_count: 0,
    total_score: null,
    started_at: '2026-12-06T10:00:00Z',
    ended_at: null,
    ...overrides,
  };
}

function ticket(action: string, status: Ticket['status'], target: unknown): Ticket {
  return {
    id: `${action}-${status}`,
    action,
    project_id: 1,
    job_id: 10,
    origin: 'agent',
    status,
    fingerprint: 'f',
    reject_reason: null,
    expires_at: '2026-12-06T12:00:00Z',
    preview: { action, title: 't', target, params: {}, impact: '', warnings: [] },
  };
}

describe('actionDisabledReason', () => {
  const kinds = ['hint', 'next', 'skip', 'finish'] as const;

  it('needs a ready Agent for every quick action', () => {
    for (const kind of kinds) {
      expect(actionDisabledReason(kind, summary(), null)).toBe('pi_not_ready');
      expect(actionDisabledReason(kind, summary(), 'spawning')).toBe('pi_not_ready');
      expect(actionDisabledReason(kind, summary(), 'streaming')).toBe('streaming');
    }
  });

  it('hint / next / skip need a question; finish does not', () => {
    const fresh = summary({ asked: 0, answered: 0 });
    expect(actionDisabledReason('hint', fresh, 'ready')).toBe('no_question');
    expect(actionDisabledReason('next', fresh, 'ready')).toBe('no_question');
    expect(actionDisabledReason('skip', fresh, 'ready')).toBe('no_question');
    expect(actionDisabledReason('finish', fresh, 'ready')).toBeNull();
    for (const kind of kinds) expect(actionDisabledReason(kind, summary(), 'ready')).toBeNull();
  });

  it('holds every action while the finish ticket is waiting for approval', () => {
    for (const kind of kinds) expect(actionDisabledReason(kind, summary(), 'ready', true)).toBe('finish_pending');
    // Pi 不就绪时先报未就绪
    expect(actionDisabledReason('finish', summary(), 'idle', true)).toBe('pi_not_ready');
  });
});

describe('elapsed', () => {
  it('counts whole seconds since the start and tolerates bad input', () => {
    expect(elapsedSeconds('2026-12-06T10:00:00Z', Date.parse('2026-12-06T10:00:45Z'))).toBe(45);
    expect(elapsedSeconds('2026-12-06T10:00:00Z', Date.parse('2026-12-06T10:00:00.900Z'))).toBe(0);
    expect(elapsedSeconds('not a date', Date.parse('2026-12-06T10:00:00Z'))).toBe(0);
    expect(elapsedSeconds('2026-12-06T10:00:00Z', 0)).toBe(0);
  });

  it('formats m:ss and h:mm:ss', () => {
    expect(formatElapsed(0)).toBe('0:00');
    expect(formatElapsed(59)).toBe('0:59');
    expect(formatElapsed(60)).toBe('1:00');
    expect(formatElapsed(3661)).toBe('1:01:01');
    expect(formatElapsed(-5)).toBe('0:00');
    expect(formatElapsed(Number.NaN)).toBe('0:00');
  });
});

describe('pendingFinishTicket', () => {
  it('finds the open finish ticket of this interview only', () => {
    const pending = ticket('finish_interview', 'pending', { job_id: 10, interview_id: 7 });
    const approved = ticket('finish_interview', 'approved', { job_id: 10, interview_id: 7 });
    expect(pendingFinishTicket({ a: pending }, 7)).toBe(pending);
    expect(pendingFinishTicket({ a: approved }, 7)).toBe(approved);
    expect(pendingFinishTicket({ a: ticket('finish_interview', 'consumed', { interview_id: 7 }) }, 7)).toBeNull();
    expect(pendingFinishTicket({ a: ticket('finish_interview', 'rejected', { interview_id: 7 }) }, 7)).toBeNull();
    expect(pendingFinishTicket({ a: ticket('create_interview', 'pending', { interview_id: 7 }) }, 7)).toBeNull();
    expect(pendingFinishTicket({ a: ticket('finish_interview', 'pending', { interview_id: 8 }) }, 7)).toBeNull();
    expect(pendingFinishTicket({ a: ticket('finish_interview', 'pending', null) }, 7)).toBeNull();
    expect(pendingFinishTicket({ a: ticket('finish_interview', 'pending', { job_id: 10 }) }, 7)).toBeNull();
  });
});

describe('interviewSeqForJob / interviewSeq / targetText', () => {
  it('returns the newest seq seen for the job and 0 otherwise', () => {
    const events: Record<number, InterviewUpdated> = {
      7: { seq: 5, summary: summary() },
      8: { seq: 9, summary: summary({ id: 8, status: 'completed' }) },
      9: { seq: 6, summary: summary({ id: 9, job_id: 11 }) },
    };
    expect(interviewSeqForJob(events, 10)).toBe(9);
    expect(interviewSeqForJob(events, 11)).toBe(6);
    expect(interviewSeqForJob(events, 12)).toBe(0);
    expect(interviewSeqForJob({}, 10)).toBe(0);
  });

  it('takes the newest seq of any interview in the project for the interviews page', () => {
    const events: Record<number, InterviewUpdated> = {
      7: { seq: 5, summary: summary() },
      9: { seq: 6, summary: summary({ id: 9, job_id: 11 }) },
    };
    expect(interviewSeq(events)).toBe(6);
    expect(interviewSeq({})).toBe(0);
  });

  it('shows the question target or a dash', () => {
    expect(targetText(summary())).toBe('8');
    expect(targetText(summary({ question_target: null }))).toBe('—');
  });
});
