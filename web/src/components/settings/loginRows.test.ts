import { describe, expect, it } from 'vitest';
import type { LoginStateView } from '../../types';
import { REFRESH_RECOMMENDED_MS, boundAccount, mergeLoginStates, refreshRecommendedAt } from './loginRows';

function view(projectId: number, status: LoginStateView['status'], expiresAt: string | null = null, accountId: number | null = 7): LoginStateView {
  return { project_id: projectId, status, account_id: accountId, account_bound: accountId !== null, cookie_expires_at: expiresAt, cookie_in_memory: true, can_collect: status === 'available' || status === 'refresh_recommended', message: '', browser: null };
}

describe('refreshRecommendedAt', () => {
  it('is the cookie expiry minus the backend refresh window', () => {
    expect(REFRESH_RECOMMENDED_MS).toBe(3 * 24 * 60 * 60 * 1000);
    expect(refreshRecommendedAt('2026-12-10T00:00:00Z')).toBe('2026-12-07T00:00:00.000Z');
    expect(refreshRecommendedAt('2026-12-08T00:00:00+08:00')).toBe('2026-12-04T16:00:00.000Z');
    expect(refreshRecommendedAt(null)).toBeNull();
    expect(refreshRecommendedAt(undefined)).toBeNull();
    expect(refreshRecommendedAt('not a date')).toBeNull();
  });
});

describe('mergeLoginStates', () => {
  const projects = [{ id: 1, name: '后端' }, { id: 2, name: '前端' }, { id: 3, name: '全栈' }];

  it('uses the live view for the current track and the REST results for the others', () => {
    const rows = mergeLoginStates(projects, 2, view(2, 'available', '2026-12-20T00:00:00Z'), {
      1: { state: view(1, 'expired', '2026-12-01T00:00:00Z') },
      3: { error: '方向不存在' },
    });
    expect(rows).toEqual([
      { projectId: 1, name: '后端', isCurrent: false, state: view(1, 'expired', '2026-12-01T00:00:00Z'), error: null },
      { projectId: 2, name: '前端', isCurrent: true, state: view(2, 'available', '2026-12-20T00:00:00Z'), error: null },
      { projectId: 3, name: '全栈', isCurrent: false, state: null, error: '方向不存在' },
    ]);
  });

  it('treats a live view that belongs to another track as not arrived yet', () => {
    const rows = mergeLoginStates(projects, 1, view(2, 'available'), {});
    expect(rows[0]).toMatchObject({ isCurrent: true, state: null, error: null });
    expect(rows[1]).toMatchObject({ isCurrent: false, state: null });
  });

  it('keeps the project order and ignores results for tracks that are gone', () => {
    expect(mergeLoginStates([projects[2]], 3, null, { 1: { state: view(1, 'missing') }, 3: { state: view(3, 'missing', null, null) } })).toEqual([
      { projectId: 3, name: '全栈', isCurrent: true, state: null, error: null },
    ]);
    expect(mergeLoginStates([], null, null, {})).toEqual([]);
    // 未选择方向：所有行都按 REST 结果
    expect(mergeLoginStates(projects, null, view(1, 'available'), { 1: { state: view(1, 'available') } })[0]).toMatchObject({ isCurrent: false, state: view(1, 'available') });
  });
});

describe('boundAccount', () => {
  it('finds the global account on any row', () => {
    expect(boundAccount([{ projectId: 1, name: 'a', isCurrent: true, state: null, error: null }, { projectId: 2, name: 'b', isCurrent: false, state: view(2, 'missing', null, 42), error: null }])).toBe(42);
    expect(boundAccount([{ projectId: 1, name: 'a', isCurrent: true, state: view(1, 'missing', null, null), error: null }])).toBeNull();
    expect(boundAccount([])).toBeNull();
  });
});
