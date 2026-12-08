import { describe, expect, it } from 'vitest';
import type { Ticket, TicketStatus } from '../../types';
import { confirmationStateVersion, createLatestRequestGate } from './auditRefresh';

function ticket(id: string, status: TicketStatus): Ticket {
  return {
    id,
    action: 'create_project',
    project_id: 1,
    job_id: null,
    origin: 'agent',
    status,
    fingerprint: 'x',
    reject_reason: null,
    expires_at: '2026-12-08T00:00:00Z',
    preview: { action: 'create_project', title: 't', target: {}, params: {}, impact: 'i', warnings: [] },
  };
}

describe('confirmationStateVersion', () => {
  it('changes when a same-size ticket map changes status and is order-independent', () => {
    const pending = { b: ticket('b', 'pending'), a: ticket('a', 'pending') };
    const approved = { a: ticket('a', 'pending'), b: ticket('b', 'approved') };
    expect(confirmationStateVersion(pending)).toBe('a:pending|b:pending');
    expect(confirmationStateVersion(approved)).toBe('a:pending|b:approved');
    expect(confirmationStateVersion(approved)).not.toBe(confirmationStateVersion(pending));
    expect(confirmationStateVersion({ b: approved.b, a: approved.a })).toBe(confirmationStateVersion(approved));
  });
});

describe('createLatestRequestGate', () => {
  it('lets only the latest deferred response commit items, errors and loading', async () => {
    const deferred = <T>() => {
      let resolve!: (value: T) => void;
      let reject!: (error: Error) => void;
      const promise = new Promise<T>((res, rej) => {
        resolve = res;
        reject = rej;
      });
      return { promise, resolve, reject };
    };
    const gate = createLatestRequestGate();
    const events: string[] = [];
    let loading = false;
    const load = async (request: Promise<string>) => {
      const generation = gate.next();
      loading = true;
      try {
        const value = await request;
        if (!gate.isCurrent(generation)) return;
        events.push(`items:${value}`);
      } catch (error) {
        if (gate.isCurrent(generation)) events.push(`error:${(error as Error).message}`);
      } finally {
        if (gate.isCurrent(generation)) loading = false;
      }
    };

    const old = deferred<string>();
    const current = deferred<string>();
    const last = deferred<string>();
    const oldLoad = load(old.promise);
    const currentLoad = load(current.promise);
    current.resolve('new-filter');
    await currentLoad;
    expect(events).toEqual(['items:new-filter']);

    const lastLoad = load(last.promise);
    old.reject(new Error('stale-error'));
    await oldLoad;
    expect(events).toEqual(['items:new-filter']);
    expect(loading).toBe(true);
    last.resolve('latest');
    await lastLoad;
    expect(events).toEqual(['items:new-filter', 'items:latest']);
    expect(loading).toBe(false);

    const stale = gate.next();
    gate.invalidate();
    expect(gate.isCurrent(stale)).toBe(false);
  });
});
