import { describe, expect, it } from 'vitest';
import type { TaskView } from '../types';
import { errorsFromDetails, errorsUnder, findPartialFile, formFromConfig, lineIndexOf, patchFromForm, rootErrors, startErrorKey } from './configForm';

const CITY_CODES = new Map([
  ['上海', 101020100],
  ['杭州', 101210100],
]);

describe('formFromConfig', () => {
  it('fills defaults for a new project (empty config)', () => {
    expect(formFromConfig({})).toEqual({
      keywords: '',
      cities: [],
      filters: { position: '', jobType: '', salary: '', experience: '', degree: '', industry: '', scale: '', stage: '' },
      newJobTarget: '40',
      maxJobs: '100',
      maxScrolls: '30',
      minSalary: '',
      blacklistKeywords: '',
      blacklistCompanies: '',
    });
    expect(formFromConfig(null)).toEqual(formFromConfig({}));
  });

  it('reads saved values, accepting numbers where the server allows them', () => {
    const form = formFromConfig({
      keywords: ['Rust', '后端开发'],
      cities: { 上海: 101020100, 杭州: 101210100 },
      filters: { salary: '405', experience: 104, jobType: 1901 },
      limits: { new_job_target: 20 },
      min_salary: 15,
      blacklist: { keywords: ['外包'], companies: ['某公司'] },
    });
    expect(form.keywords).toBe('Rust\n后端开发');
    expect(form.cities).toEqual(['上海', '杭州']);
    expect(form.filters.salary).toBe('405');
    expect(form.filters.experience).toBe('104');
    expect(form.filters.degree).toBe('');
    expect(form.newJobTarget).toBe('20');
    expect(form.maxJobs).toBe('100');
    expect(form.minSalary).toBe('15');
    expect(form.blacklistKeywords).toBe('外包');
  });

  it('treats min_salary 0 / null as unlimited and ignores malformed shapes', () => {
    expect(formFromConfig({ min_salary: 0 }).minSalary).toBe('');
    expect(formFromConfig({ min_salary: null }).minSalary).toBe('');
    expect(formFromConfig({ keywords: 'x', cities: [], filters: [] }).cities).toEqual([]);
  });
});

describe('patchFromForm', () => {
  it('splits, normalizes and dedupes keyword lines like the server', () => {
    const { patch, unknownCities } = patchFromForm({ ...formFromConfig({}), keywords: ' Rust　开发 \nRust 开发\n（后端）\n\n  ', cities: ['上海'] }, CITY_CODES);
    expect(unknownCities).toEqual([]);
    expect(patch.keywords).toEqual(['Rust 开发', '(后端)']);
    expect(patch.cities).toEqual({ 上海: 101020100 });
  });

  it('sends all six known keys, omitting blank limits and blank min_salary', () => {
    const { patch } = patchFromForm({ ...formFromConfig({}), newJobTarget: '', maxScrolls: ' 12 ', minSalary: '' }, CITY_CODES);
    expect(Object.keys(patch).sort()).toEqual(['blacklist', 'cities', 'filters', 'keywords', 'limits', 'min_salary']);
    expect(patch.limits).toEqual({ max_jobs: 100, max_scrolls: 12 });
    expect(patch.min_salary).toBeNull();
    expect(patch.blacklist).toEqual({ keywords: [], companies: [] });
    expect(Object.keys(patch.filters as object)).toHaveLength(8);
  });

  it('converts numbers and passes unparseable input through for the server to reject', () => {
    const { patch } = patchFromForm({ ...formFromConfig({}), newJobTarget: '20', maxJobs: 'abc', minSalary: '12.5', blacklistCompanies: '某某 科技\n某某　科技\n某某科技' }, CITY_CODES);
    expect(patch.limits).toEqual({ new_job_target: 20, max_jobs: 'abc', max_scrolls: 30 });
    expect(patch.min_salary).toBe(12.5);
    // 全角空格规范化后与半角版本去重；中间无空格的是另一家公司
    expect((patch.blacklist as { companies: string[] }).companies).toEqual(['某某 科技', '某某科技']);
  });

  it('reports selected cities missing from the city table', () => {
    const { patch, unknownCities } = patchFromForm({ ...formFromConfig({}), cities: ['上海', 'Atlantis'] }, CITY_CODES);
    expect(unknownCities).toEqual(['Atlantis']);
    expect(patch.cities).toEqual({ 上海: 101020100 });
  });

  it('round-trips a saved config', () => {
    const saved = {
      keywords: ['Rust', '后端开发'],
      cities: { 上海: 101020100 },
      filters: { position: '', jobType: '', salary: '405', experience: '', degree: '', industry: '', scale: '', stage: '' },
      limits: { new_job_target: 20, max_jobs: 100, max_scrolls: 30 },
      min_salary: 15,
      blacklist: { keywords: ['外包'], companies: [] },
    };
    expect(patchFromForm(formFromConfig(saved), CITY_CODES).patch).toEqual(saved);
  });
});

describe('field errors', () => {
  it('extracts errors from VALIDATION details in either shape', () => {
    const list = [{ field: 'keywords[2]', message: '长度需在 2–24 个字符之间' }];
    expect(errorsFromDetails({ errors: list })).toEqual(list);
    expect(errorsFromDetails(list)).toEqual(list);
    expect(errorsFromDetails({ errors: 'x' })).toEqual([]);
    expect(errorsFromDetails([{ field: 1, message: 'x' }, { field: 'a' }, null])).toEqual([]);
  });

  it('groups errors by root key and resolves textarea line numbers', () => {
    const errors = [
      { field: 'config', message: '采集配置必须是 JSON 对象' },
      { field: 'keywords[2]', message: '太短' },
      { field: 'keywords', message: '最多 10 项' },
      { field: 'limits.max_jobs', message: '需在 1–500 之间' },
      { field: 'cities.上海', message: '不在城市码表内' },
    ];
    expect(errorsUnder(errors, 'keywords').map((e) => e.field)).toEqual(['keywords[2]', 'keywords']);
    expect(errorsUnder(errors, 'limits').map((e) => e.field)).toEqual(['limits.max_jobs']);
    expect(rootErrors(errors).map((e) => e.field)).toEqual(['config']);
    expect(lineIndexOf('keywords[2]', 'keywords')).toBe(3);
    expect(lineIndexOf('keywords', 'keywords')).toBeNull();
    expect(lineIndexOf('blacklist.keywords[0]', 'keywords')).toBeNull();
  });
});

describe('findPartialFile', () => {
  const task = (id: number, status: TaskView['status'], extra: Partial<TaskView> = {}): TaskView => ({
    id,
    project_id: 1,
    project_name: 'p',
    kind: 'collection',
    status,
    params: {},
    progress: { keyword_index: 0, keyword_total: 0, city_index: 0, city_total: 0, collected: 0, added: 0, inserted: 0, updated: 0, rejected: 0, scrolls: 0 },
    stats: null,
    error_code: null,
    error_message: null,
    log_path: null,
    started_at: null,
    finished_at: null,
    ...extra,
  });

  it('returns the newest terminal task that left a partial snapshot', () => {
    const tasks = [
      task(5, 'running'),
      task(4, 'done', { stats: { partial_file: 'projects/1/crawl_partial.json', pending_details: 3 } }),
      task(3, 'stopped', { stats: { partial_file: 'older.json', pending_details: 9 } }),
    ];
    expect(findPartialFile(tasks)).toEqual({ file: 'projects/1/crawl_partial.json', pending: 3 });
  });

  it('has nothing to resume once a later process_partial finished the snapshot', () => {
    const tasks = [
      task(5, 'done', { params: { mode: 'process_partial' }, stats: { partial_file: null } }),
      task(4, 'stopped', { stats: { partial_file: 'x.json' } }),
    ];
    expect(findPartialFile(tasks)).toBeNull();
    // 被停止 / 失败的续采不删除快照
    expect(findPartialFile([task(5, 'stopped', { params: { mode: 'process_partial' } }), task(4, 'stopped', { stats: { partial_file: 'x.json' } })])).toEqual({ file: 'x.json', pending: 0 });
    expect(findPartialFile([task(5, 'failed', { params: { mode: 'process_partial' } }), task(4, 'done', { stats: { partial_file: null } })])).toBeNull();
  });
});

describe('startErrorKey', () => {
  it('maps known start failure codes and leaves the rest to the server message', () => {
    expect(startErrorKey('TASK_RUNNING')).toBe('collection.error.TASK_RUNNING');
    expect(startErrorKey('CDP_PORT_IN_USE')).toBe('collection.error.CDP_PORT_IN_USE');
    expect(startErrorKey('INTERNAL')).toBeNull();
  });
});
