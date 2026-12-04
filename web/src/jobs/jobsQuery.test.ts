import { describe, expect, it } from 'vitest';
import type { JobCard } from '../types';
import { buildQuery, DEFAULT_FILTER, isDefaultFilter, mergeFresh, mergePage, parseNumberInput } from './jobsQuery';

function card(id: number, score: number | null = null, title = `job ${id}`): JobCard {
  return {
    id,
    project_id: 1,
    boss_job_id: `boss-${id}`,
    encrypt_job_id: `eid-${id}`,
    title,
    company: 'ACME',
    city: '上海',
    district: '浦东',
    salary_text: '20-30K',
    salary_avg: 25,
    salary_tier: '15-30K',
    experience: '3-5年',
    degree: '本科',
    skills: ['Rust'],
    brand: null,
    hr: null,
    url: `https://www.zhipin.com/job_detail/eid-${id}.html`,
    security_id: '',
    coarse_score: score,
    coarse_confidence: score === null ? null : 'medium',
    fit_level: null,
    coarse_reasons: null,
    live_status: 'open',
    is_new: false,
    first_seen_at: '2026-12-04T10:00:00+08:00',
    last_seen_at: '2026-12-04T10:00:00+08:00',
    similarity_key: null,
  };
}

describe('buildQuery', () => {
  it('always sends sort and drops empty fields', () => {
    expect(buildQuery(DEFAULT_FILTER)).toEqual({ query: { sort: 'latest' }, error: null });
    expect(buildQuery({ ...DEFAULT_FILTER, keyword: '  Rust  ', city: '上海', sort: 'score' })).toEqual({
      query: { sort: 'score', keyword: 'Rust', city: '上海' },
      error: null,
    });
  });

  it('maps numbers and flags to server parameter names', () => {
    const result = buildQuery({
      ...DEFAULT_FILTER,
      salaryMin: '15',
      salaryMax: '30.5',
      experience: '3-5年',
      degree: '本科',
      scoreMin: '3.5',
      onlyNew: true,
      candidatesOnly: true,
      liveStatus: 'open',
      sort: 'salary',
    });
    expect(result.error).toBeNull();
    expect(result.query).toEqual({
      sort: 'salary',
      experience: '3-5年',
      degree: '本科',
      live_status: 'open',
      is_new: 1,
      candidates_only: 1,
      salary_min: 15,
      salary_max: 30.5,
      score_min: 3.5,
    });
  });

  it('rejects malformed or out-of-range numbers instead of sending them', () => {
    expect(buildQuery({ ...DEFAULT_FILTER, salaryMin: 'abc' }).error).toBe('salaryMin');
    expect(buildQuery({ ...DEFAULT_FILTER, salaryMin: '-1' }).error).toBe('salaryMin');
    expect(buildQuery({ ...DEFAULT_FILTER, salaryMax: '10001' }).error).toBe('salaryMax');
    expect(buildQuery({ ...DEFAULT_FILTER, salaryMin: '30', salaryMax: '20' }).error).toBe('salaryRange');
    expect(buildQuery({ ...DEFAULT_FILTER, salaryMin: '20', salaryMax: '20' }).error).toBeNull();
    expect(buildQuery({ ...DEFAULT_FILTER, scoreMin: '6' }).error).toBe('scoreMin');
    expect(buildQuery({ ...DEFAULT_FILTER, scoreMin: 'x' }).error).toBe('scoreMin');
    // 错误结果里不包含任何薪资 / 分数参数，避免半成品请求
    expect(buildQuery({ ...DEFAULT_FILTER, salaryMin: '30', salaryMax: '20', scoreMin: '4' }).query).toEqual({ sort: 'latest' });
  });

  it('parses number inputs leniently', () => {
    expect(parseNumberInput('')).toBeUndefined();
    expect(parseNumberInput('  ')).toBeUndefined();
    expect(parseNumberInput('12.5')).toBe(12.5);
    expect(parseNumberInput('1e3')).toBe(1000);
    expect(parseNumberInput('Infinity')).toBeNull();
    expect(parseNumberInput('abc')).toBeNull();
  });

  it('detects the default filter regardless of whitespace', () => {
    expect(isDefaultFilter(DEFAULT_FILTER)).toBe(true);
    expect(isDefaultFilter({ ...DEFAULT_FILTER, keyword: '   ' })).toBe(true);
    expect(isDefaultFilter({ ...DEFAULT_FILTER, onlyNew: true })).toBe(false);
    expect(isDefaultFilter({ ...DEFAULT_FILTER, sort: 'score' })).toBe(false);
  });
});

describe('paging helpers', () => {
  it('appends only unseen jobs when loading the next page', () => {
    const existing = [card(3), card(2), card(1)];
    expect(mergePage(existing, [card(2), card(1), card(0)])).toEqual([card(3), card(2), card(1), card(0)]);
    expect(mergePage([], [card(5)])).toEqual([card(5)]);
  });

  it('refreshes known jobs in place and prepends new ones after jobs.updated', () => {
    const existing = [card(3), card(2, null), card(1)];
    const fresh = [card(9, 4.2), card(3, 4.8), card(2, 3.1)];
    const merged = mergeFresh(existing, fresh);
    expect(merged.map((job) => job.id)).toEqual([9, 3, 2, 1]);
    expect(merged[1].coarse_score).toBe(4.8);
    expect(merged[2].coarse_score).toBe(3.1);
    expect(merged[3]).toBe(existing[2]);
    // 没有新岗位时顺序不变
    expect(mergeFresh(existing, [card(1)]).map((job) => job.id)).toEqual([3, 2, 1]);
  });
});
