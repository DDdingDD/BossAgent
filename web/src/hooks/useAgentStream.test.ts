import { describe, expect, it } from 'vitest';
import { initialState, parseJobsUpdated, parseProfileUpdated, reducer } from './useAgentStream';
import type { ConfirmationResolved, Ticket } from '../types';

function ticket(id: string, status: Ticket['status'] = 'pending'): Ticket {
  return {
    id,
    action: 'create_project',
    project_id: 1,
    job_id: null,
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
